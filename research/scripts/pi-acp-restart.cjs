// Run with the pinned Node. Each phase starts a separate Warp test process.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const { createInterface } = require("node:readline");
const fs = require("node:fs/promises");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { chunk } = require("./pi-acp-isolation.cjs");
const { prepareAdapter } = require("./pi-acp-native.cjs");

const test = "ai::agent_sdk::driver::harness::acp::attended::tests::attended_pi_restores_across_processes";
const interruptedExit = 73;

async function main() {
  const root = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "warp-pi-restart-")));
  const source = path.join(root, "project-instructions.md");
  const counts = { alpha: 0, beta: 0 };
  const errors = [];
  let phase = "seed";
  async function respond(req, res) {
    const match = /^\/(alpha|beta)\/v1\/chat\/completions$/.exec(req.url);
    assert.ok(match && req.method === "POST", "unexpected model route");
    const label = match[1];
    const call = ++counts[label];
    const parts = [];
    for await (const part of req) parts.push(part);
    const { messages, model } = JSON.parse(Buffer.concat(parts).toString());
    assert.equal(model, "offline-test");
    const body = JSON.stringify(messages);
    const users = messages.filter(message => message.role === "user")
      .map(message => JSON.stringify(message.content));
    assert.ok(users.at(-1).includes("Use restart fixture context."));
    assert.ok(!body.includes(label === "alpha" ? "beta-private-" : "alpha-private-"));
    const opening = "Continue the task from Warp conversation";
    if (phase === "seed" && label === "alpha" && call === 1) {
      assert.equal(users.length, 1);
      assert.ok(users[0].includes("alpha-private-original"));
    } else if (phase === "seed" && label === "alpha" && call === 2) {
      assert.equal(users.length, 1);
      assert.ok(users[0].includes(opening));
    } else if (phase === "restore" && label === "alpha" && call === 3) {
      assert.equal(users.length, 2);
      assert.ok(users[0].includes(opening));
      assert.ok(users[1].includes("continue"));
      const replies = messages.filter(message => message.role === "assistant")
        .map(message => JSON.stringify(message.content));
      assert.equal(replies.filter(reply => reply.includes("alpha-destination-reply")).length, 1);
    } else if (label === "beta" && phase === "seed" && call === 1) {
      assert.equal(users.length, 1);
      assert.ok(users[0].includes("beta-private-original"));
    } else if (phase === "restore" && label === "alpha" && call === 4) {
      assert.equal(users.length, 1);
      assert.ok(users[0].includes("start fixture"));
    } else if (label === "beta" && phase === "restore" && call === 3) {
      assert.equal(users.length, 2);
      assert.ok(users[0].includes("beta-private-original") && users[1].includes("continue"));
      assert.ok(!body.includes("beta-private-interrupted"));
    } else if (phase === "restore" && label === "beta" && call === 4) {
      assert.equal(users.length, 3);
      assert.ok(users.at(-1).includes("wait for stop"));
    } else if (phase === "restore" && label === "beta" && call === 5) {
      assert.ok(users.at(-1).includes("after stop"));
      assert.equal(users.filter(user => user.includes("wait for stop")).length, 1, "the stopped prompt was replayed");
    } else {
      assert.equal(phase, "seed", "restoring the interrupted pane invoked the provider");
      assert.equal(label, "beta");
      assert.equal(call, 2, "the write turn was replayed");
      assert.equal(users.length, 1);
      assert.ok(users[0].includes("beta-private-interrupted"));
    }

    console.log(phase, label, "request", call);
    res.writeHead(200, { "Content-Type": "text/event-stream" });
    if (label === "beta" && phase === "restore" && call === 4) {
      chunk(res, "beta-stop-checkpoint");
      await fs.writeFile(path.join(root, "stop-streaming"), "");
      return;
    }
    if (label === "beta" && phase === "seed" && call === 2) {
      const tool = { index: 0, id: "beta-private-write", type: "function",
        function: { name: "write", arguments: JSON.stringify({
          path: "beta-private-marker.txt", content: "beta-private-effect",
        }) } };
      res.write("data: " + JSON.stringify({ id: "chatcmpl-restart", object: "chat.completion.chunk",
        model: "offline-test", choices: [{ index: 0, delta: { role: "assistant", tool_calls: [tool] },
          finish_reason: null }] }) + "\n\n");
      chunk(res, "", "tool_calls");
    } else {
      const reply = label === "alpha"
        ? ["alpha-source-reply", "alpha-destination-reply", "alpha-restored-reply", "alpha-started-reply"][call - 1]
        : (phase === "seed" ? "beta-original-reply" : "beta-restored-reply");
      chunk(res, reply);
      chunk(res, "", "stop");
    }
    res.end("data: [DONE]\n\n");
  }

  const server = http.createServer((req, res) => {
    respond(req, res).catch(error => {
      errors.push(error);
      console.error(error);
      res.writeHead(400).end();
    });
  });
  try {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const adapter = await prepareAdapter(root, ["alpha", "beta"], server.address().port, false);
    const extensions = path.join(root, "beta", "agent", "extensions");
    await fs.mkdir(extensions);
    await fs.copyFile(path.join(__dirname, "pi-acp-interrupt-write.ts"), path.join(extensions, "interrupt-write.ts"));
    await fs.writeFile(source, "Use restart fixture context.\n");
    const env = { ...process.env, WARP_PI_FIXTURE_ADAPTER: adapter, WARP_PI_PROJECT_INSTRUCTIONS: source,
      WARP_PI_STATE_DIR: path.join(root, "state") };
    const cwd = path.resolve(__dirname, "../..");
    const build = spawn("cargo", ["test", "--offline", "-p", "warp", "--lib", "--features", "gui",
      "--no-run", "--message-format=json"], { cwd, env, stdio: ["ignore", "pipe", "inherit"] });
    const buildExit = once(build, "close");
    const lines = createInterface({ input: build.stdout });
    let executable;
    for await (const line of lines) {
      const message = JSON.parse(line);
      if (message.reason === "compiler-message" && message.message.rendered) {
        process.stderr.write(message.message.rendered);
      }
      if (message.reason === "compiler-artifact" && message.target.name === "warp" &&
          message.profile.test && message.executable) {
        executable = message.executable;
      }
    }
    assert.equal((await buildExit)[0], 0, "could not build Warp test executable");
    assert.ok(executable, "could not find Warp test executable");
    for (const stage of ["seed", "restore", "receipt"]) {
      phase = stage;
      const child = spawn(executable, [test, "--exact", "--ignored", "--nocapture"], {
        cwd, stdio: "inherit", env: { ...env, WARP_PI_RESTART_PHASE: stage },
      });
      const [exitCode] = await once(child, "close");
      assert.deepEqual(errors, []);
      assert.equal(exitCode, stage === "seed" ? interruptedExit : 0, "Warp restart phase failed: " + stage);
      assert.deepEqual(counts, stage === "seed" ? { alpha: 2, beta: 2 } : { alpha: 4, beta: 5 });
      assert.equal(await fs.readFile(path.join(root, "beta", "write-count.txt"), "utf8"), "write\n");
    }
    console.log("PASS: same Warp and Pi IDs after restart, one follow-up per restored session, handoff source reopened, interrupted write ran once, local turn status survived restart, stale stop left the newer turn running, exact stop cancelled it, a follow-up after stop completed without replaying the stopped prompt, agent start submitted once and its retry kept the same IDs across restart");
  } finally {
    server.closeAllConnections();
    server.close();
    await fs.rm(root, { recursive: true, force: true, maxRetries: 5 });
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
