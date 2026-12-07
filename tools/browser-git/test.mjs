import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { chromium } from "playwright";

const root = await mkdtemp(join(tmpdir(), "ocs-browser-git-"));
const remote = join(root, "private.git");
const fixture = join(root, "fixture");
const git = (...args) => execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
const work = (...args) => git("-C", fixture, ...args);
const bytes = (value) => Buffer.from(value).toString("base64");
const token = "fixture-password";
const auth = "Basic " + bytes("tester:" + token);
let online = true;
let browser;
const requests = [];
const app = createServer(async (req, res) => {
  const path = new URL(req.url, "http://localhost").pathname;
  if (path === "/") {
    res.setHeader("Content-Security-Policy", "default-src 'self'; connect-src 'self' http://127.0.0.1:*");
    return res.end('<script src="/ocs-git.js"></script>');
  }
  if (!["/ocs-git.js", "/ocs-git-worker.js"].includes(path)) return res.writeHead(404).end();
  requests.push(path);
  res.setHeader("Content-Type", "application/javascript");
  res.end(await readFile(new URL("../../web" + path, import.meta.url)));
});
const server = createServer((req, res) => {
  res.setHeader("Access-Control-Allow-Origin", origin);
  res.setHeader("Access-Control-Allow-Headers", "authorization, content-type, git-protocol");
  res.setHeader("Access-Control-Allow-Methods", "GET, POST, OPTIONS");
  if (req.method === "OPTIONS") return res.writeHead(204).end();
  if (!online) return res.writeHead(503).end();
  if (req.headers.authorization !== auth) {
    res.setHeader("WWW-Authenticate", 'Basic realm="Git fixture"');
    return res.writeHead(401).end();
  }
  const url = new URL(req.url, "http://localhost");
  const cgi = spawn("git", ["http-backend"], { env: { ...process.env,
    GIT_PROJECT_ROOT: root, GIT_HTTP_EXPORT_ALL: "1", REQUEST_METHOD: req.method,
    REMOTE_USER: "tester", PATH_INFO: url.pathname, QUERY_STRING: url.search.slice(1),
    CONTENT_TYPE: req.headers["content-type"] || "", CONTENT_LENGTH: req.headers["content-length"] || "",
    HTTP_GIT_PROTOCOL: req.headers["git-protocol"] || "",
  } });
  req.pipe(cgi.stdin);
  cgi.stdin.on("error", () => {});
  let output = Buffer.alloc(0);
  cgi.stdout.on("data", (chunk) => {
    if (res.headersSent) return res.write(chunk);
    output = Buffer.concat([output, chunk]);
    const end = output.indexOf("\r\n\r\n");
    if (end < 0) return;
    for (const header of output.subarray(0, end).toString().split("\r\n")) {
      const colon = header.indexOf(":");
      const key = header.slice(0, colon);
      const value = header.slice(colon + 1).trim();
      if (key.toLowerCase() === "status") res.statusCode = parseInt(value, 10);
      else res.setHeader(key, value);
    }
    res.write(output.subarray(end + 4));
  });
  cgi.on("close", () => res.end());
});
const listen = (s) => new Promise((resolve) => s.listen(0, "127.0.0.1", () =>
  resolve("http://127.0.0.1:" + s.address().port)));
const origin = await listen(app);
const endpoint = await listen(server);
try {
  git("init", "--bare", "--initial-branch=drawings", remote);
  git("init", "--bare", "--initial-branch=empty-default", join(root, "empty.git"));
  git("init", "--initial-branch=drawings", fixture);
  work("config", "user.name", "Git fixture");
  work("config", "user.email", "fixture@example.invalid");
  const change = async (path, data) => {
    await writeFile(join(fixture, path), data);
    work("add", "--", path);
    work("commit", "-m", "Fixture " + path);
    work("push", remote, "drawings");
  };
  await change("plan.dwg", Buffer.from([0, 255, 13, 10]));
  browser = await chromium.launch(process.env.CHROME_PATH ? { executablePath: process.env.CHROME_PATH } : {});
  const context = await browser.newContext();
  let page = await context.newPage();
  await page.goto(origin);
  assert.deepEqual(requests, ["/ocs-git.js"], "Worker should load lazily");
  const url = endpoint + "/private.git";
  const call = (op, args = {}, tab = page) => tab.evaluate(async (input) =>
    JSON.parse(await globalThis.ocsGitRequest(JSON.stringify(input))), { url, username: "tester", token, op, ...args });
  const success = async (...args) => {
    const result = await call(...args);
    assert.equal(result.ok, true, JSON.stringify(result));
    return result;
  };
  const state = async (expected, ...args) => {
    const result = await success(...args);
    assert.equal(result.state, expected, JSON.stringify(result));
    return result;
  };
  const path = "plan.dwg";
  assert.equal((await call("list", { token: "wrong" })).ok, false);
  assert.deepEqual(await success("list"), { ok: true, paths: [path], branch: "drawings", state: "synced" });
  const original = await success("read", { path });
  assert.equal(original.data, bytes([0, 255, 13, 10]));
  assert.equal((await call("save", { path: "../escape.dwg", version: "", data: bytes("bad") })).ok, false);
  assert.equal((await call("save", { path, version: "", data: bytes("stale") })).ok, false);
  assert.equal((await call("save", { path, version: original.version, data: "_malformed" })).ok, false);
  online = false;
  const local = await state("pending", "save", { path, version: original.version, data: bytes("offline") });
  await page.reload();
  await page.close();
  page = await context.newPage();
  await page.goto(origin);
  assert.equal((await state("pending", "read", { path })).version, local.version);
  await state("pending", "list");
  online = true;
  await change("notes.txt", "other path");
  await state("synced", "sync");
  assert.equal(git("--git-dir", remote, "show", "drawings:plan.dwg"), "offline");
  assert.equal(git("--git-dir", remote, "show", "drawings:notes.txt"), "other path");
  work("pull", "--ff-only", remote, "drawings");
  online = false;
  await state("pending", "save", { path, version: local.version, data: bytes("local divergence") });
  await change("plan.dwg", "remote divergence");
  online = true;
  await state("conflict", "sync");
  await state("conflict", "list");
  assert.equal((await state("conflict", "read", { path })).data, bytes("local divergence"));
  assert.equal(git("--git-dir", remote, "show", "drawings:plan.dwg"), "remote divergence");
  await state("synced", "save", { path: "copies/plan.dwg", version: "", data: bytes("local divergence") });
  assert.equal(git("--git-dir", remote, "show", "drawings:copies/plan.dwg"), "local divergence");
  await state("conflict", "sync");
  const clean = await browser.newPage();
  await clean.goto(origin);
  await state("synced", "list", {}, clean);
  assert.equal((await state("synced", "read", { path: "copies/plan.dwg" }, clean)).data, bytes("local divergence"));
  await clean.close();
  const { revisions } = await success("history", { path });
  assert.equal(revisions.length, 3);
  assert.equal((await success("historical", { path, id: revisions.at(-1).id })).data, original.data);
  assert.equal((await state("synced", "read", { path, remote: true })).data, bytes("remote divergence"));
  assert.equal((await state("conflict", "read", { path })).data, bytes("local divergence"));
  await state("synced", "sync", { use_remote: true });
  assert.equal((await success("historical", { path, id: revisions[0].id })).data, bytes("local divergence"));
  const canonical = await state("synced", "read", { path });
  assert.equal(canonical.data, bytes("remote divergence"));
  await state("synced", "save", { path, version: canonical.version, data: bytes("resolved edit") });
  assert.equal(git("--git-dir", remote, "show", "drawings:plan.dwg"), "resolved edit");
  const empty = { url: endpoint + "/empty.git" };
  assert.deepEqual(await success("list", empty), { ok: true, paths: [], branch: "empty-default", state: "synced" });
  await state("synced", "save", { ...empty, path, version: "", data: bytes("first") });
  assert.equal(git("--git-dir", join(root, "empty.git"), "show", "empty-default:plan.dwg"), "first");
  const tab = await page.context().newPage();
  await tab.goto(origin);
  const first = await success("read", { ...empty, path });
  const concurrent = await Promise.all([
    call("save", { ...empty, path, version: first.version, data: bytes("A") }),
    call("save", { ...empty, path, version: first.version, data: bytes("B") }, tab),
  ]);
  assert.equal(concurrent.filter((result) => result.ok && result.state === "synced").length, 1);
  assert.equal(concurrent.filter((result) => !result.ok && result.error.includes("local drawing changed")).length, 1);
  console.log("Browser Git integration passed against authenticated git http-backend");
} finally {
  await browser?.close();
  app.close();
  server.close();
  await rm(root, { recursive: true, force: true });
}
