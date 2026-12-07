// The worker and its Git engine are loaded only on the first Git request.
(() => {
  const workerUrl = new URL("ocs-git-worker.js?v=1", document.currentScript.src);
  const unavailable = JSON.stringify({ ok: false, error: "The browser Git worker is unavailable." });
  const calls = new Map();
  let worker;
  let nextId = 0;

  function start() {
    const instance = new Worker(workerUrl, { name: "Open CAD Studio Git" });
    const fail = () => {
      if (worker !== instance) return;
      instance.terminate();
      worker = undefined;
      for (const resolve of calls.values()) resolve(unavailable);
      calls.clear();
    };
    instance.onerror = fail;
    instance.onmessageerror = fail;
    instance.onmessage = ({ data: { id, output } }) => {
      calls.get(id)?.(output);
      calls.delete(id);
    };
    return instance;
  }

  globalThis.ocsGitRequest = (input) => new Promise((resolve) => {
    const id = nextId++;
    try {
      worker ??= start();
      calls.set(id, resolve);
      worker.postMessage({ id, input });
    } catch {
      calls.delete(id);
      resolve(unavailable);
    }
  });
})();
