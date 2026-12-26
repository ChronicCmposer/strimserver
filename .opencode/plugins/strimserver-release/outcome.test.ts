import assert from "node:assert/strict";
import { test } from "node:test";

import { formatJobOutcome } from "./outcome.ts";

test("formatJobOutcome reports steps and capped tails", () => {
  const result = {
    format: 1,
    tool: "strimserver_release_build",
    root: "/repo",
    jobDir: "/state/job",
    status: "failed",
    exitCode: 2,
    createdAt: "2026-12-25T00:00:00.000Z",
    finishedAt: "2026-12-25T00:01:00.000Z",
    stdoutTail: "building...",
    stderrTail: "fatal error",
    steps: [
      {
        index: 0,
        key: "build",
        label: "build release targets",
        command: "bazel",
        args: ["build"],
        status: "failed",
        exitCode: 2,
        stdoutTail: "building...",
        stderrTail: "fatal error",
      },
    ],
  };
  const outcome = formatJobOutcome(result as any, "release build");
  assert.equal(outcome.ok, false);
  assert.match(outcome.content, /release build failed \(exit 2\)/);
  assert.match(outcome.content, /logs: \/state\/job/);
  assert.match(outcome.content, /- build release targets: failed \(exit 2\)/);
  assert.match(outcome.content, /stdout tail:\nbuilding\.\.\./);
  assert.match(outcome.content, /stderr tail:\nfatal error/);
  assert.deepEqual(outcome.metadata, {
    status: "failed",
    exitCode: 2,
    jobDir: "/state/job",
    steps: [
      {
        index: 0,
        key: "build",
        label: "build release targets",
        status: "failed",
        exitCode: 2,
      },
    ],
  });
});
