import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, readdirSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

import {
  OUTPUT_TAIL_BYTES,
  cancelJob,
  pollJob,
  readJobResult,
  readJobState,
  startJob,
} from "./runner.ts";

const stateBase = mkdtempSync(path.join(tmpdir(), "strimserver-runner-state-"));
process.env.XDG_STATE_HOME = stateBase;
const root = mkdtempSync(path.join(tmpdir(), "strimserver-runner-root-"));

async function waitForDone(jobDir: string, timeoutMs = 8000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const snapshot = pollJob(jobDir);
    if (snapshot.done && snapshot.result) return snapshot.result;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(`timed out waiting for ${jobDir}`);
}

test("startJob runs sequential steps and persists logs/result", async () => {
  const data = startJob({
    tool: "test_success",
    root,
    callId: "success-1",
    steps: [
      {
        key: "one",
        label: "first step",
        command: "/bin/sh",
        args: ["-c", "printf hello; printf oops >&2"],
      },
      {
        key: "two",
        label: "second step",
        command: "/bin/sh",
        args: ["-c", "printf world"],
      },
    ],
  });
  assert.equal(data.format, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(data)), data);
  const result = await waitForDone(data.jobDir);
  assert.equal(result.status, "succeeded");
  assert.equal(result.exitCode, 0);
  assert.equal(result.steps.length, 2);
  assert.ok(result.steps.every((step) => step.status === "completed"));
  assert.equal(result.stdoutTail, "helloworld");
  assert.equal(result.stderrTail, "oops");
  assert.equal(result.steps[0].stdoutTail, "hello");
  assert.ok(existsSync(path.join(data.jobDir, "result.json")));
  assert.ok(existsSync(path.join(data.jobDir, "stdout.log")));
  assert.ok(existsSync(path.join(data.jobDir, "stderr.log")));
  assert.deepEqual(readJobResult(data.jobDir), result);
  assert.equal(readJobState(data.jobDir).status, "succeeded");
});

test("startJob reports a failing step and stops later steps", async () => {
  const data = startJob({
    tool: "test_failure",
    root,
    callId: "failure-1",
    steps: [
      {
        key: "fail",
        label: "failing step",
        command: "/bin/sh",
        args: ["-c", "printf bad-news >&2; exit 7"],
      },
      {
        key: "never",
        label: "never runs",
        command: "/bin/true",
        args: [],
      },
    ],
  });
  const result = await waitForDone(data.jobDir);
  assert.equal(result.status, "failed");
  assert.equal(result.exitCode, 7);
  assert.equal(result.steps[0].status, "failed");
  assert.equal(result.steps[0].exitCode, 7);
  assert.ok(result.steps[0].stderrTail.includes("bad-news"));
  assert.equal(result.steps[1].status, "pending");
});

test("allowFailure keeps the job running and records the nonzero exit", async () => {
  const data = startJob({
    tool: "test_allow_failure",
    root,
    callId: "allow-failure-1",
    steps: [
      {
        key: "soft-fail",
        label: "soft failure",
        command: "/bin/sh",
        args: ["-c", "exit 4"],
        allowFailure: true,
      },
    ],
  });
  const result = await waitForDone(data.jobDir);
  assert.equal(result.status, "succeeded");
  assert.equal(result.exitCode, 4);
  assert.equal(result.steps[0].status, "completed");
  assert.equal(result.steps[0].exitCode, 4);
});

test("returned stdout/stderr tails are capped while full logs remain on disk", async () => {
  const data = startJob({
    tool: "test_tail",
    root,
    callId: "tail-1",
    steps: [
      {
        key: "large",
        label: "large output",
        command: "/bin/sh",
        args: [
          "-c",
          "i=0; while [ $i -lt 17000 ]; do printf x; i=$((i+1)); done",
        ],
      },
    ],
  });
  const result = await waitForDone(data.jobDir);
  assert.equal(result.status, "succeeded");
  assert.equal(result.stdoutTail.length, OUTPUT_TAIL_BYTES);
  assert.ok(result.stdoutTail.endsWith("xxxx"));
  assert.ok(
    statSync(path.join(data.jobDir, "stdout.log")).size >= 17000,
  );
});

test("cancelJob kills the detached process group and records cancellation", async () => {
  const data = startJob({
    tool: "test_cancel",
    root,
    callId: "cancel-1",
    steps: [
      {
        key: "sleep",
        label: "long sleep",
        command: "/bin/sh",
        args: ["-c", "sleep 30"],
      },
    ],
  });
  await new Promise((resolve) => setTimeout(resolve, 200));
  const running = readJobState(data.jobDir);
  const pid = running.steps[0].pid ?? 0;
  assert.ok(pid > 0);
  cancelJob(data.jobDir);
  const result = readJobResult(data.jobDir);
  assert.ok(result);
  assert.equal(result?.status, "cancelled");
  assert.equal(result?.steps[0].status, "cancelled");
  function liveGroupMembers(group: number): string[] | undefined {
    try {
      const members: string[] = [];
      for (const entry of readdirSync("/proc")) {
        if (!/^\d+$/.test(entry)) continue;
        let stat: string;
        try {
          stat = readFileSync(`/proc/${entry}/stat`, "utf8");
        } catch {
          continue;
        }
        const close = stat.lastIndexOf(")");
        if (close < 0) continue;
        const fields = stat.slice(close + 1).trim().split(/\s+/);
        if (
          Number.parseInt(fields[2] ?? "", 10) === group &&
          fields[0] !== "Z" &&
          fields[0] !== "X"
        ) {
          members.push(entry);
        }
      }
      return members;
    } catch {
      return undefined;
    }
  }
  const live = liveGroupMembers(pid);
  if (live === undefined) {
    assert.throws(() => process.kill(-pid, 0));
  } else {
    assert.deepEqual(live, []);
  }
});

test("repeating start for the same call is idempotent", async () => {
  const options = {
    tool: "test_duplicate",
    root,
    callId: "duplicate-1",
    steps: [
      {
        key: "echo",
        label: "echo",
        command: "/bin/sh",
        args: ["-c", "printf once"],
      },
    ],
  };
  const first = startJob(options);
  const second = startJob(options);
  assert.deepEqual(second, first);
  const result = await waitForDone(first.jobDir);
  assert.equal(result.stdoutTail, "once");
});
