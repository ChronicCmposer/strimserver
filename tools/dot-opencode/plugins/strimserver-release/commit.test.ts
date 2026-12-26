import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

import { planCommit } from "./commit.ts";
import { commitOutcome } from "./outcome.ts";
import {
  pollJob,
  readJobResult,
  startJob,
} from "./runner.ts";

const base = mkdtempSync(path.join(tmpdir(), "strimserver-commit-"));
const home = path.join(base, "home");
const templates = path.join(base, "templates");
mkdirSync(home, { recursive: true });
mkdirSync(templates, { recursive: true });
process.env.HOME = home;
process.env.XDG_STATE_HOME = path.join(base, "state");
process.env.GIT_CONFIG_GLOBAL = "/dev/null";
process.env.GIT_CONFIG_NOSYSTEM = "1";
process.env.GIT_TEMPLATE_DIR = templates;
process.env.GIT_TERMINAL_PROMPT = "0";

function git(cwd: string, args: string[]): string {
  const result = spawnSync("git", args, {
    cwd,
    env: process.env,
    encoding: "utf8",
  });
  if (result.error) throw result.error;
  assert.equal(
    result.status,
    0,
    `git ${args.join(" ")} failed: ${result.stderr}`,
  );
  return result.stdout.trim();
}

async function waitForDone(jobDir: string, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const snapshot = pollJob(jobDir);
    if (snapshot.done && snapshot.result) return snapshot.result;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`timed out waiting for ${jobDir}`);
}

test("planCommit and durable execution commit and push to every remote", async () => {
  const root = path.join(base, "repo");
  const origin = path.join(base, "origin.git");
  const github = path.join(base, "github.git");
  mkdirSync(root);
  git(base, ["init", "-q", "-b", "dev", root]);
  git(base, ["init", "-q", "--bare", "-b", "dev", origin]);
  git(base, ["init", "-q", "--bare", "-b", "dev", github]);
  git(root, ["config", "user.name", "Test User"]);
  git(root, ["config", "user.email", "test@example.com"]);
  writeFileSync(path.join(root, "file.txt"), "one\n");
  git(root, ["add", "file.txt"]);
  git(root, ["commit", "-q", "-m", "initial"]);
  git(root, ["remote", "add", "origin", origin]);
  git(root, ["remote", "add", "github", github]);
  git(root, ["push", "-q", "origin", "dev"]);
  git(root, ["push", "-q", "github", "dev"]);

  assert.throws(() => planCommit(root, "clean"), /working tree is clean/);
  writeFileSync(path.join(root, "file.txt"), "two\n");
  assert.throws(() => planCommit(root, "   "), /message must not be empty/);

  const plan = planCommit(root, "second commit");
  assert.equal(plan.branch, "dev");
  assert.deepEqual(plan.remotes, ["github", "origin"]);
  assert.deepEqual(
    plan.steps.map((step) => step.key),
    ["add", "commit", "commit-hash", "push:github", "push:origin"],
  );
  const pushSteps = plan.steps.filter((step) => step.key.startsWith("push:"));
  for (const step of pushSteps) {
    assert.deepEqual(step.args, ["push", step.args[1], "HEAD:dev"]);
    assert.ok(!step.args.includes("--force"));
    assert.equal(step.allowFailure, true);
  }

  const data = startJob({
    tool: "test_commit",
    root,
    callId: "commit-1",
    steps: plan.steps,
  });
  const result = await waitForDone(data.jobDir);
  const outcome = commitOutcome(result);
  assert.equal(outcome.ok, true, outcome.errorMessage);
  assert.match(outcome.hash, /^[0-9a-f]{40}$/);
  assert.equal(outcome.branch, "dev");
  assert.deepEqual(
    outcome.remotes.map((remote) => remote.remote),
    ["github", "origin"],
  );
  assert.ok(outcome.remotes.every((remote) => remote.ok));
  assert.match(outcome.content, /pushed to github, origin/);
  assert.equal(git(root, ["rev-parse", "HEAD"]), outcome.hash);
  assert.equal(git(root, ["log", "-1", "--pretty=%s"]), "second commit");
  assert.equal(git(origin, ["rev-parse", "refs/heads/dev"]), outcome.hash);
  assert.equal(git(github, ["rev-parse", "refs/heads/dev"]), outcome.hash);
  assert.equal(readJobResult(data.jobDir)?.status, "succeeded");
});

test("planCommit rejects a repository without remotes", () => {
  const root = path.join(base, "no-remotes");
  mkdirSync(root);
  git(base, ["init", "-q", "-b", "dev", root]);
  git(root, ["config", "user.name", "Test User"]);
  git(root, ["config", "user.email", "test@example.com"]);
  writeFileSync(path.join(root, "file.txt"), "one\n");
  git(root, ["add", "file.txt"]);
  git(root, ["commit", "-q", "-m", "initial"]);
  writeFileSync(path.join(root, "file.txt"), "two\n");
  assert.throws(() => planCommit(root, "second"), /no configured git remotes/);
});

test("commitOutcome reports a failed remote push with the commit hash", () => {
  const result = {
    format: 1,
    tool: "strimserver_commit",
    root: "/repo",
    jobDir: "/state/job",
    status: "succeeded",
    exitCode: 1,
    createdAt: new Date().toISOString(),
    stdoutTail: "",
    stderrTail: "",
    steps: [
      {
        index: 0,
        key: "add",
        label: "stage",
        command: "git",
        args: ["add", "-A"],
        status: "completed",
        exitCode: 0,
        stdoutTail: "",
        stderrTail: "",
      },
      {
        index: 1,
        key: "commit",
        label: "commit",
        command: "git",
        args: ["commit", "-m", "msg"],
        status: "completed",
        exitCode: 0,
        stdoutTail: "",
        stderrTail: "",
      },
      {
        index: 2,
        key: "commit-hash",
        label: "hash",
        command: "git",
        args: ["rev-parse", "HEAD"],
        status: "completed",
        exitCode: 0,
        stdoutTail: "a".repeat(40) + "\n",
        stderrTail: "",
      },
      {
        index: 3,
        key: "push:origin",
        label: "push origin",
        command: "git",
        args: ["push", "origin", "HEAD:dev"],
        status: "completed",
        exitCode: 0,
        stdoutTail: "",
        stderrTail: "",
      },
      {
        index: 4,
        key: "push:github",
        label: "push github",
        command: "git",
        args: ["push", "github", "HEAD:dev"],
        status: "completed",
        exitCode: 1,
        stdoutTail: "",
        stderrTail: "rejected by hook",
      },
    ],
  };
  const outcome = commitOutcome(result as any);
  assert.equal(outcome.ok, false);
  assert.equal(outcome.hash, "a".repeat(40));
  assert.match(outcome.errorMessage, /push to github failed \(exit 1\): rejected by hook/);
  assert.match(outcome.errorMessage, /pushed to: origin/);
  assert.deepEqual(outcome.remotes, [
    { remote: "origin", ok: true, exitCode: 0 },
    { remote: "github", ok: false, exitCode: 1 },
  ]);
});
