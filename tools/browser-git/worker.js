import git from "isomorphic-git";
import LightningFS from "@isomorphic-git/lightning-fs";

class RequestError extends Error {}
class Conflict extends RequestError {}
const oid = /^[0-9a-f]{40}$/;
const drawing = /\.(dwg|dxf|dwt)$/i;
const validPart = (part) => part && !/^\.{1,2}$|^\.git(?:[ .:]|$)|^git~1$/i.test(part)
  && !/[\\:\x00-\x1f\x7f]/.test(part);
const regular = (entry) => entry?.type === "blob" && /^100(?:644|755)$/.test(entry.mode);
const same = (a, b) => a?.oid === b?.oid && a?.mode === b?.mode;
const synced = { state: "synced" };
const pending = { state: "pending", detail: "Could not contact or update the Git remote. Check connectivity, credentials, and CORS, then retry Sync." };

function remoteUrl(input) {
  let url;
  try { url = new URL(input); } catch {}
  if (!url || !["https:", "http:"].includes(url.protocol) || url.username || url.password
    || url.search || url.hash || /%2f|%5c/i.test(url.pathname)) {
    throw new RequestError("Enter an HTTP(S) Git clone URL without credentials, query, or fragment.");
  }
  if (url.protocol === "http:" && !["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)) {
    throw new RequestError("Use HTTPS for Git remotes outside localhost.");
  }
  return url.href.replace(/\/+$/, "");
}

function decode(data) {
  try {
    if (typeof data !== "string" || !/^(?:[\w+/]{4})*(?:[\w+/]{2}==|[\w+/]{3}=)?$/.test(data)) throw Error();
    const binary = atob(data);
    if (btoa(binary) !== data) throw Error();
    return Uint8Array.from(binary, (c) => c.charCodeAt(0));
  } catch {
    throw new RequestError("Drawing data must be standard padded base64.");
  }
}

function encode(blob) {
  let raw = "";
  for (let i = 0; i < blob.length; i += 16384) raw += String.fromCharCode(...blob.subarray(i, i + 16384));
  return btoa(raw);
}

function transport(url, { username, token }) {
  let supportsUnborn = false;
  const headers = {};
  if (token) {
    const name = username || "x-access-token";
    if (typeof name !== "string" || typeof token !== "string" || /[:\r\n]/.test(name)) {
      throw new RequestError("Invalid Git credentials.");
    }
    headers.Authorization = "Basic " + encode(new TextEncoder().encode(name + ":" + token));
  }
  return { url, get headers() { return { ...headers }; }, http: {
    async request({ url: target, method, headers, body }) {
      if (!target.startsWith(url + "/")) throw new RequestError("Unexpected Git HTTP endpoint.");
      let payload;
      if (body) {
        const chunks = [];
        for await (const chunk of body) chunks.push(chunk);
        // isomorphic-git parses unborn refs but does not yet request them.
        if (supportsUnborn && new TextDecoder().decode(chunks[0]) === "0014command=ls-refs\n") {
          chunks.splice(-1, 0, new TextEncoder().encode("000bunborn\n"));
        }
        payload = new Blob(chunks);
      }
      const response = await fetch(target, {
        method, headers, body: payload, credentials: "omit", cache: "no-store", redirect: "error",
        signal: AbortSignal.timeout(60000),
      });
      if (response.status === 401 || response.status === 403) {
        throw new RequestError("Git authentication failed or access was denied.");
      }
      if (!response.ok) throw new RequestError("Git HTTP request failed (status " + response.status + ").");
      const bytes = new Uint8Array(await response.arrayBuffer());
      if (method === "GET" && target.endsWith("service=git-upload-pack")) {
        supportsUnborn = /ls-refs=[^\n]*\bunborn\b/.test(new TextDecoder().decode(bytes));
      }
      return { url: target, method, statusCode: response.status, statusMessage: response.statusText,
        headers: Object.fromEntries(response.headers), body: [bytes] };
    },
  } };
}

async function repository(name, net) {
  const fs = new LightningFS(name);
  const g = { fs, gitdir: "/repo" };
  try { await fs.promises.stat("/repo/config"); }
  catch (err) {
    if (err.code !== "ENOENT") throw err;
    await git.init({ ...g, bare: true, defaultBranch: "main" });
    await git.addRemote({ ...g, remote: "origin", url: net.url, force: true });
  }
  const resolve = async (ref) => {
    try { return await git.resolveRef({ ...g, ref }); }
    catch (err) { if (err.code !== "NotFoundError") throw err; return null; }
  };
  const writeRef = (ref, value, symbolic = false) => git.writeRef({ ...g, ref, value, force: true, symbolic });
  const commit = async (id) => id ? (await git.readCommit({ ...g, oid: id })).commit : null;
  const tree = async (id) => id ? (await git.readTree({ ...g, oid: id })).tree : [];
  const writeTree = (entries) => git.writeTree({ ...g, tree: entries });
  const walkPath = async (id, parts) => {
    const entry = (await tree(id)).find((e) => e.path === parts[0]);
    if (parts.length === 1 || !entry) return entry;
    if (entry.type !== "tree") throw new Conflict("A file occupies a parent folder of this drawing.");
    return walkPath(entry.oid, parts.slice(1));
  };
  const replace = async (id, parts, blob) => {
    const entries = await tree(id);
    const path = parts[0];
    const old = entries.find((entry) => entry.path === path);
    const entry = parts.length === 1
      ? { path, oid: blob, mode: old?.mode || "100644", type: "blob" }
      : { path, oid: await replace(old?.oid, parts.slice(1), blob), mode: "040000", type: "tree" };
    return writeTree([...entries.filter((e) => e.path !== path), entry]);
  };
  const drawings = async (id, prefix = "") => {
    const result = [];
    for (const e of await tree(id)) {
      if (!validPart(e.path) || e.path.includes("/")) continue;
      const path = prefix + e.path;
      if (e.type === "tree") result.push(...await drawings(e.oid, path + "/"));
      else if (regular(e) && drawing.test(path)) result.push(path);
    }
    return result;
  };
  // Replay whole blob changes, never line-merge CAD data. Compare recursively so
  // independent changes even in the same folder can be replayed.
  const mergeTree = async (base, local, remote, prefix = "") => {
    if (local === base) return remote;
    if (remote === base || remote === local) return local;
    const maps = await Promise.all([base, local, remote].map(async (id) =>
      new Map((await tree(id)).map((e) => [e.path, e]))));
    const merged = [];
    for (const path of new Set(maps.flatMap((map) => [...map.keys()]))) {
      const [b, l, r] = maps.map((map) => map.get(path));
      let entry;
      if (same(b, l)) entry = r;
      else if (same(b, r) || same(l, r)) entry = l;
      else if ((!b || b.type === "tree") && l?.type === "tree" && r?.type === "tree") {
        entry = { ...r, oid: await mergeTree(b?.oid, l.oid, r.oid, prefix + path + "/") };
      } else throw new Conflict("Both versions changed " + prefix + path + ". Your local Git commit was kept.");
      if (entry) merged.push(entry);
    }
    return writeTree(merged);
  };
  const writeCommit = (value) => git.writeCommit({ ...g, commit: value });
  const replay = async (local, remote) => {
    if (!local || local === remote) return remote;
    if (!remote) return local;
    const bases = await git.findMergeBase({ ...g, oids: [local, remote] });
    if (bases.length !== 1) throw new Conflict("The remote has unrelated history. Your local Git commits were kept.");
    const [base] = bases;
    if (base === local) return remote;
    if (base === remote) return local;
    const changes = [];
    for (let tip = local; tip !== base;) {
      const c = await commit(tip);
      if (c.parent.length !== 1) throw new Conflict("The Git histories cannot be safely replayed.");
      const before = await commit(c.parent[0]);
      changes.push([before.tree, c]);
      tip = c.parent[0];
    }
    let tip = remote;
    for (const [before, c] of changes.reverse()) {
      const current = await commit(tip);
      const merged = await mergeTree(before, c.tree, current.tree);
      if (merged !== current.tree) tip = await writeCommit({
        tree: merged, parent: [tip], message: c.message, author: c.author, committer: c.committer,
      });
    }
    return tip;
  };
  const connected = async () => {
    try { await fs.promises.stat("/repo/ocs-connected"); return true; }
    catch (err) { if (err.code !== "ENOENT") throw err; return false; }
  };
  const currentRef = () => git.resolveRef({ ...g, ref: "HEAD", depth: 2 });
  const update = async (push, { copy, useRemote, readRemote } = {}) => {
    let localRef = await currentRef();
    let local = await resolve(localRef);
    try {
      const refs = await git.listServerRefs({ ...net, symrefs: true });
      const head = refs.find((e) => e.ref === "HEAD");
      const branches = refs.filter((e) => e.ref.startsWith("refs/heads/"));
      const ref = head?.target || branches.find((e) => e.oid === head?.oid)?.ref
        || (branches.length === 1 ? branches[0].ref : null) || (!branches.length ? localRef : null);
      if (!ref?.startsWith("refs/heads/")) throw new Conflict("The remote does not advertise a default branch.");
      if (ref !== localRef) {
        if (local && !useRemote && !readRemote) {
          throw new Conflict("The remote default branch changed. Your local Git commits were kept.");
        }
        if (!local && !useRemote && !readRemote) {
          await writeRef("HEAD", ref, true);
          localRef = ref;
        }
      }
      const advertised = branches.find((e) => e.ref === ref)?.oid;
      const previous = await resolve("refs/ocs/remote");
      if (!advertised && previous) throw new Conflict("The remote branch was removed. Your local Git commits were kept.");
      let remote = null;
      if (advertised) {
        ({ fetchHead: remote } = await git.fetch({
          ...g, ...net, remote: "origin", ref, remoteRef: ref, singleBranch: true, tags: false,
        }));
        if (!oid.test(remote || "")) return pending;
        if (!useRemote && !readRemote && previous && previous !== remote && !await git.isDescendent({ ...g, oid: remote, ancestor: previous })) {
          throw new Conflict("The remote branch history was rewritten. Your local Git commits were kept.");
        }
      }
      if (readRemote) {
        if (!remote) throw new RequestError("The remote branch has no commits.");
        return { ...synced, remote };
      }
      if (useRemote) {
        if (!remote) throw new RequestError("The remote branch has no commits to adopt.");
        if (local && local !== remote) {
          await writeRef("refs/ocs/archive/" + local, local);
          await fs.promises.flush();
        }
        const destination = await resolve(ref);
        if (destination && destination !== local && destination !== remote) {
          await writeRef("refs/ocs/archive/" + destination, destination);
          await fs.promises.flush();
        }
        await writeRef(ref, remote);
        if (localRef !== ref) await writeRef("HEAD", ref, true);
        await writeRef("refs/ocs/remote", remote);
        await fs.promises.writeFile("/repo/ocs-connected", "1");
        return synced;
      }
      await fs.promises.writeFile("/repo/ocs-connected", "1");
      const pushTip = async (tip) => {
        const candidate = "refs/ocs/push";
        await writeRef(candidate, tip);
        const result = await git.push({ ...g, ...net, ref: candidate, remoteRef: ref, force: false,
          onPrePush: ({ remoteRef }) => remoteRef.oid === (remote || "0".repeat(40)),
        });
        if (!result.ok || result.refs?.[ref]?.ok === false) throw new RequestError("The remote rejected the Git push.");
        await writeRef("refs/ocs/remote", tip);
      };
      let next;
      try { next = await replay(local, remote); }
      catch (err) {
        if (!(err instanceof Conflict) || !copy || !remote) throw err;
        // A Save As to a fresh path can publish just that copy, without
        // discarding or publishing the still-conflicting original commit.
        const before = await commit(remote);
        if (await walkPath(before.tree, copy.parts)) throw err;
        const tree = await replace(before.tree, copy.parts, copy.blob);
        const tip = await writeCommit({ ...copy.commit, tree, parent: [remote] });
        await pushTip(tip);
        return { state: "synced", detail: "The copy was pushed. The original drawing still has a Git conflict." };
      }
      if (next && next !== local) {
        await writeRef(localRef, next);
        await fs.promises.flush();
      }
      if (remote) await writeRef("refs/ocs/remote", remote);
      if (next === remote) return synced;
      if (!push) return { state: "pending", detail: "Local Git commits are waiting to be pushed." };
      await pushTip(next);
      return synced;
    } catch (err) {
      if (err instanceof Conflict) return { state: "conflict", detail: err.message };
      if (err.code === "UserCanceledError") return { state: "pending", detail: "The remote advanced during push. Retry Sync." };
      return err instanceof RequestError ? { ...pending, detail: err.message } : pending;
    } finally {
      await fs.promises.flush();
    }
  };
  return { g, fs, resolve, connected, currentRef, commit, writeCommit, writeRef, walkPath, replace, drawings, update };
}

async function perform(r, net, name) {
  const parts = typeof r.path === "string" ? r.path.split("/") : [];
  if (["read", "save", "history", "historical"].includes(r.op) &&
      (!parts.length || parts.length > 128 || !parts.every(validPart) || !drawing.test(r.path))) {
    throw new RequestError("Choose a safe repository-relative drawing path (.dwg, .dxf, or .dwt).");
  }
  const bytes = r.op === "save" ? decode(r.data) : null;
  const repo = await repository(name, net);
  const { g, fs, resolve, connected, currentRef, commit, writeCommit, writeRef, walkPath, replace, drawings, update } = repo;
  if (r.op === "sync") return update(true, { useRemote: r.use_remote === true });
  if (r.op === "list") {
    const result = await update(false);
    const ref = await currentRef();
    const local = await resolve(ref);
    if (!await connected() && result.state !== "synced") throw new RequestError(result.detail);
    return { paths: (await drawings((await commit(local))?.tree)).sort(),
      branch: ref.slice("refs/heads/".length), ...result };
  }
  if (r.op === "save" && !await connected()) {
    const result = await update(false);
    if (result.state !== "synced") throw new RequestError(result.detail);
  }
  const canonical = r.op === "read" && r.remote === true;
  const { remote, ...status } = r.op === "read" ? await update(false, { readRemote: canonical }) : {};
  if (canonical && !remote) throw new RequestError(status.detail);
  const ref = await currentRef();
  const local = canonical ? remote : await resolve(ref);
  const head = await commit(local);
  switch (r.op) {
    case "save": {
      const entry = await walkPath(head?.tree, parts);
      if (entry && !regular(entry)) throw new RequestError("This Git path is not a regular drawing file.");
      if (r.version !== (entry?.oid || "")) throw new RequestError("The local drawing changed. Reopen it or save a copy.");
      const blob = await git.writeBlob({ ...g, blob: bytes });
      if (blob === entry?.oid) {
        const parent = await commit(head.parent[0]);
        const added = !await walkPath(parent?.tree, parts);
        return { version: blob, ...await update(true, { copy: added ? { blob, parts, commit: head } : null }) };
      }
      const identity = { name: "Open CAD Studio", email: "opencadstudio@localhost",
        timestamp: Math.floor(Date.now() / 1000), timezoneOffset: 0 };
      const value = {
        tree: await replace(head?.tree, parts, blob),
        parent: local ? [local] : [],
        message: (typeof r.message === "string" && r.message.trim() ? r.message.trim() : "Save " + r.path) + "\n",
        author: identity, committer: identity,
      };
      await writeRef(ref, await writeCommit(value));
      await fs.promises.flush();
      return { version: blob, ...await update(true, { copy: !entry ? { blob, parts, commit: value } : null }) };
    }
    case "history": {
      const revisions = [];
      for (const { oid: id, commit: c } of local ? await git.log({ ...g, ref }) : []) {
        const entry = await walkPath(c.tree, parts).catch((err) => { if (!(err instanceof Conflict)) throw err; });
        if (!regular(entry)) continue;
        const parents = await Promise.all(c.parent.map(async (p) =>
          walkPath((await commit(p)).tree, parts).catch((err) => { if (!(err instanceof Conflict)) throw err; })));
        if (!parents.some((p) => same(p, entry))) revisions.push({ id, message: c.message.trimEnd() });
      }
      return { revisions };
    }
    case "read":
    case "historical": {
      if (r.op === "historical" && (typeof r.id !== "string" || !oid.test(r.id))) {
        throw new RequestError("Invalid Git revision ID.");
      }
      const c = r.op === "read" ? head : await commit(r.id);
      const entry = await walkPath(c?.tree, parts);
      if (!regular(entry)) throw new RequestError("Drawing not found in this Git revision.");
      const { blob } = await git.readBlob({ ...g, oid: entry.oid });
      return { version: entry.oid, data: encode(blob), ...status };
    }
    default: throw new RequestError("Unknown Git operation.");
  }
}

async function request(input) {
  try {
    const r = JSON.parse(input);
    const url = remoteUrl(r?.url);
    const net = transport(url, r);
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(url));
    const key = "ocs-git-v1-" + Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
    const result = await navigator.locks.request(key, () => perform(r, net, key));
    return JSON.stringify({ ok: true, ...result });
  } catch (err) {
    return JSON.stringify({ ok: false, error: err instanceof RequestError ? err.message :
      err instanceof SyntaxError ? "Invalid Git request JSON." : "Git operation failed. Check browser storage and repository availability." });
  }
}

self.onmessage = async ({ data: { id, input } }) => self.postMessage({ id, output: await request(input) });
