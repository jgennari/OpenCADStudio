# Browser Git worker

From this directory, run `npm ci` and `npm run build`. Commit the generated
`web/ocs-git-worker.js` and both accompanying notice files. Trunk copies these
assets directly. No CDN, runtime npm install, or separate bundler step is
required when building the editor.

Run `npx playwright install chromium` and `npm test`, or set `CHROME_PATH` to
a local Chrome executable. Tests use a temporary authenticated smart HTTP
server backed by `git http-backend` and never touch a deployed repository.

The page exposes `globalThis.ocsGitRequest(jsonString)` and starts the worker
on demand. Repositories are bare and stored in IndexedDB via LightningFS.
Web Locks serialize operations for each URL across editor tabs. Drawing
updates write blobs, trees, and commits without checking out any remote files.
Transport requires CORS when cross-origin. The remote must allow the editor
origin, GET and POST, and the Authorization, Content-Type, and Git-Protocol
request headers. Credentials are passed per request and are not stored.

`list` and ordinary `read` report branch sync state, including cached offline
or conflicted state. `read` with `remote: true` reads canonical bytes without
changing the local branch. `sync` with `use_remote: true` archives the local
tip and adopts the canonical tip without pushing. Normal sync never
force-pushes.
