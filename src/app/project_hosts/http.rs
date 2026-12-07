use super::{HostedDocument, Project, Token};
use crate::ui::project_hosts::HostError;
use serde::Deserialize;
use url::Url;

const MAX_BODY: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Connection {
    pub base: Url,
    pub token: Token,
}

pub fn base_url(raw: &str) -> Option<Url> {
    let raw = raw.trim();
    let (scheme, authority) = raw.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || authority.starts_with(['/', '\\'])
    {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let trimmed = url.path().trim_end_matches('/').to_owned();
    url.set_path(&trimmed);
    Some(url)
}

fn route(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .expect("validated HTTP URL")
        .pop_if_empty()
        .extend(segments);
    url
}

fn api(base: &Url, project: Option<(&str, &str)>, path: Option<&str>) -> Result<Url, HostError> {
    let mut url = route(base, &["api", "v1", "projects"]);
    if let Some((id, resource)) = project {
        // URL's special schemes cannot represent an isolated dot segment.
        if matches!(id, "" | "." | "..") {
            return Err(HostError::Protocol);
        }
        url.path_segments_mut()
            .expect("validated HTTP URL")
            .push(id)
            .push(resource);
    }
    if let Some(path) = path {
        url.query_pairs_mut().append_pair("path", path);
    }
    Ok(url)
}

pub fn history(base: &Url, id: &str, path: &str) -> Url {
    let mut url = route(base, &["projects", ""]);
    url.query_pairs_mut()
        .append_pair("project", id)
        .append_pair("path", path);
    url
}

fn etag(version: &str) -> Result<String, HostError> {
    if version.is_empty()
        || !version
            .bytes()
            .all(|b| b == 0x21 || (0x23..=0x7e).contains(&b))
    {
        return Err(HostError::Protocol);
    }
    Ok(format!("\"{version}\""))
}

struct Response {
    body: Vec<u8>,
    tag: Option<String>,
}

fn json<T: serde::de::DeserializeOwned>(response: Response) -> Result<T, HostError> {
    serde_json::from_slice(&response.body).map_err(|_| HostError::Protocol)
}

impl Connection {
    pub async fn projects(&self) -> Result<Vec<Project>, HostError> {
        #[derive(Deserialize)]
        struct List {
            projects: Vec<Project>,
        }
        Ok(json::<List>(
            request(
                self,
                "GET",
                api(&self.base, None, None)?,
                None,
                vec![],
                None,
            )
            .await?,
        )?
        .projects)
    }

    pub async fn create(&self, name: &str) -> Result<Project, HostError> {
        let body = serde_json::to_vec(&serde_json::json!({"name": name}))
            .map_err(|_| HostError::Protocol)?;
        json(
            request(
                self,
                "POST",
                api(&self.base, None, None)?,
                Some(body),
                vec![("Content-Type", "application/json".into())],
                None,
            )
            .await?,
        )
    }

    pub async fn documents(&self, id: &str) -> Result<Vec<HostedDocument>, HostError> {
        #[derive(Deserialize)]
        struct List {
            documents: Vec<HostedDocument>,
        }
        Ok(json::<List>(
            request(
                self,
                "GET",
                api(&self.base, Some((id, "documents")), None)?,
                None,
                vec![],
                None,
            )
            .await?,
        )?
        .documents)
    }

    pub async fn open(&self, id: &str, path: &str) -> Result<(Vec<u8>, String), HostError> {
        let response = request(
            self,
            "GET",
            api(&self.base, Some((id, "file")), Some(path))?,
            None,
            vec![],
            None,
        )
        .await?;
        let tag = response.tag.ok_or(HostError::Protocol)?;
        let version = tag
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .ok_or(HostError::Protocol)?;
        etag(version)?;
        Ok((response.body, version.to_owned()))
    }

    pub async fn save(
        &self,
        id: &str,
        path: &str,
        version: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<String, HostError> {
        #[derive(Deserialize)]
        struct Ack {
            version: String,
        }
        let condition = match version {
            Some(token) => ("If-Match", etag(token)?),
            None => ("If-None-Match", "*".into()),
        };
        let ack: Ack = json(
            request(
                self,
                "PUT",
                api(&self.base, Some((id, "file")), Some(path))?,
                Some(bytes),
                vec![("Content-Type", "application/octet-stream".into())],
                Some(condition),
            )
            .await?,
        )?;
        etag(&ack.version)?;
        Ok(ack.version)
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn worker<T: Send + 'static>(
    run: impl FnOnce() -> Result<T, HostError> + Send + 'static,
) -> Result<T, HostError> {
    let (send, recv) = iced::futures::channel::oneshot::channel();
    std::thread::Builder::new()
        .name("ocs-project-host".into())
        .spawn(move || {
            let _ = send.send(run());
        })
        .map_err(|_| HostError::Network)?;
    recv.await.map_err(|_| HostError::Network)?
}

#[cfg(not(target_arch = "wasm32"))]
async fn request(
    connection: &Connection,
    method: &'static str,
    url: Url,
    body: Option<Vec<u8>>,
    mut headers: Vec<(&'static str, String)>,
    condition: Option<(&'static str, String)>,
) -> Result<Response, HostError> {
    use ureq::http::Request;
    headers.extend(condition);
    if !connection.token.0.is_empty() {
        headers.push(("Authorization", format!("Bearer {}", connection.token.0)));
    }
    worker(move || {
        let agent = ocs_base::network::agent(std::time::Duration::from_secs(60));
        let mut request = Request::builder().method(method).uri(url.as_str());
        for (key, value) in headers {
            request = request.header(key, value);
        }
        // Keep an absent GET body distinct from an empty PUT body.
        let response = if let Some(body) = body {
            agent.run(
                agent
                    .configure_request(request.body(body).map_err(|_| HostError::Protocol)?)
                    .max_redirects(0)
                    .http_status_as_error(false)
                    .build(),
            )
        } else {
            agent.run(
                agent
                    .configure_request(request.body(()).map_err(|_| HostError::Protocol)?)
                    .max_redirects(0)
                    .http_status_as_error(false)
                    .build(),
            )
        }
        .map_err(|_| HostError::Network)?;
        let (head, mut body) = response.into_parts();
        if !head.status.is_success() {
            return Err(HostError::Status(head.status.as_u16()));
        }
        let tag = head
            .headers
            .get("ETag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = body
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(|_| HostError::Network)?;
        Ok(Response { body, tag })
    })
    .await
}

#[cfg(target_arch = "wasm32")]
async fn request(
    connection: &Connection,
    method: &'static str,
    url: Url,
    body: Option<Vec<u8>>,
    mut headers: Vec<(&'static str, String)>,
    condition: Option<(&'static str, String)>,
) -> Result<Response, HostError> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestCache, RequestCredentials, RequestInit, RequestRedirect};
    let init = RequestInit::new();
    init.set_method(method);
    init.set_cache(RequestCache::NoStore);
    init.set_credentials(RequestCredentials::Omit);
    init.set_redirect(RequestRedirect::Error);
    let window = web_sys::window().ok_or(HostError::Network)?;
    let abort = web_sys::AbortController::new().map_err(|_| HostError::Network)?;
    init.set_signal(Some(&abort.signal()));
    if let Some(body) = body {
        init.set_body(&js_sys::Uint8Array::from(body.as_slice()).into());
    }
    let request =
        Request::new_with_str_and_init(url.as_str(), &init).map_err(|_| HostError::Protocol)?;
    headers.extend(condition);
    if !connection.token.0.is_empty() {
        headers.push(("Authorization", format!("Bearer {}", connection.token.0)));
    }
    for (key, value) in headers {
        request
            .headers()
            .set(key, &value)
            .map_err(|_| HostError::Protocol)?;
    }
    let timeout =
        wasm_bindgen::closure::Closure::wrap(Box::new(move || abort.abort()) as Box<dyn FnMut()>);
    let timer = window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            timeout.as_ref().unchecked_ref(),
            60_000,
        )
        .map_err(|_| HostError::Network)?;
    struct Deadline(web_sys::Window, i32);
    impl Drop for Deadline {
        fn drop(&mut self) {
            self.0.clear_timeout_with_handle(self.1);
        }
    }
    let _deadline = Deadline(window.clone(), timer);
    let response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .ok()
        .and_then(|v| v.dyn_into::<web_sys::Response>().ok())
        .ok_or(HostError::Network)?;
    if !response.ok() {
        return Err(HostError::Status(response.status()));
    }
    let headers = response.headers();
    let tag = headers.get("ETag").map_err(|_| HostError::Protocol)?;
    if headers
        .get("Content-Length")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|n| n > MAX_BODY)
    {
        return Err(HostError::Protocol);
    }
    let array: JsValue = JsFuture::from(response.array_buffer().map_err(|_| HostError::Network)?)
        .await
        .map_err(|_| HostError::Network)?;
    let bytes = js_sys::Uint8Array::new(&array);
    if u64::from(bytes.length()) > MAX_BODY {
        return Err(HostError::Protocol);
    }
    Ok(Response {
        body: bytes.to_vec(),
        tag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_and_opaque_parameters() {
        let base = base_url("https://example.test:8443/my%20prefix///").unwrap();
        let url = api(&base, Some(("group/a %", "file")), Some("sub/a & é.dwg")).unwrap();
        assert_eq!(
            url.path(),
            "/my%20prefix/api/v1/projects/group%2Fa%20%25/file"
        );
        assert_eq!(url.query_pairs().next().unwrap().1, "sub/a & é.dwg");
        assert_eq!(
            history(&base, "group/a %", "sub/a & é.dwg").path(),
            "/my%20prefix/projects/"
        );
        assert_eq!(
            api(&base_url("http://localhost:19181/").unwrap(), None, None)
                .unwrap()
                .path(),
            "/api/v1/projects"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn native_transport_sends_raw_bytes_with_conditional_headers() {
        use iced::futures::executor::block_on;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let steps = [
                (
                    "PUT",
                    "if-none-match: *",
                    "200 OK",
                    "",
                    r#"{"version":"created"}"#,
                ),
                ("GET", "", "200 OK", "ETag: \"created\"\r\n", "drawing"),
                (
                    "PUT",
                    "if-match: \"created\"",
                    "412 Precondition Failed",
                    "",
                    "",
                ),
                (
                    "PUT",
                    "if-match: \"fresh\"",
                    "200 OK",
                    "",
                    r#"{"version":"updated"}"#,
                ),
            ];
            for (method, condition, status, etag, body) in steps {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    line.trim_end(),
                    format!("{method} /prefix/api/v1/projects/opaque%2Fid/file?path=sub%2Fa+%26+b.dwg HTTP/1.1")
                );
                let mut headers = Vec::new();
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    let normalized = line.trim_end().to_ascii_lowercase();
                    if normalized.is_empty() {
                        break;
                    }
                    headers.push(normalized);
                }
                assert!(headers
                    .iter()
                    .any(|h| h == "authorization: bearer test-token"));
                if method == "PUT" {
                    assert!(headers.iter().any(|h| h == condition));
                    let len = headers
                        .iter()
                        .find_map(|h| h.strip_prefix("content-length: "))
                        .unwrap()
                        .parse()
                        .unwrap();
                    let mut bytes = vec![0; len];
                    reader.read_exact(&mut bytes).unwrap();
                    assert_eq!(bytes, [0, 255, 7]);
                }
                write!(socket, "HTTP/1.1 {status}\r\n{etag}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let connection = Connection {
            base: base_url(&format!("http://{addr}/prefix/")).unwrap(),
            token: Token("test-token".into()),
        };
        let path = "sub/a & b.dwg";
        let id = "opaque/id";
        let bytes = vec![0, 255, 7];
        assert_eq!(
            block_on(connection.save(id, path, None, bytes.clone())).unwrap(),
            "created"
        );
        assert_eq!(
            block_on(connection.open(id, path)).unwrap(),
            (b"drawing".to_vec(), "created".into())
        );
        assert!(matches!(
            block_on(connection.save(id, path, Some("created"), bytes.clone())),
            Err(HostError::Status(412))
        ));
        assert_eq!(
            block_on(connection.save(id, path, Some("fresh"), bytes)).unwrap(),
            "updated"
        );
        server.join().unwrap();
    }

    #[test]
    fn rejects_ambiguous_urls_and_invalid_validators() {
        for invalid in [
            "host:1234",
            "ftp://example.test",
            "https://user@example.test",
            "https://example.test/?q=1",
            "https://example.test/#id",
        ] {
            assert!(base_url(invalid).is_none(), "{invalid}");
        }
        assert_eq!(etag("opaque-12").unwrap(), "\"opaque-12\"");
        for invalid in ["", "foo bar", "\"foo\"", "x\r\ny"] {
            assert!(etag(invalid).is_err());
        }
    }
}
