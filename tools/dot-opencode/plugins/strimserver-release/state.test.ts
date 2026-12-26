import assert from "node:assert/strict";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

import {
  callKey,
  createCallDir,
  ensureWritableDir,
  projectStateDir,
  pruneOldCalls,
  readJsonFile,
  sha256Hex,
  stateBaseDir,
  writeJsonAtomic,
} from "./state.ts";

test("stateBaseDir prefers XDG_STATE_HOME and falls back to HOME/.local/state", () => {
  assert.equal(
    stateBaseDir({ XDG_STATE_HOME: "/tmp/xdg-state", HOME: "/home/x" }),
    "/tmp/xdg-state",
  );
  assert.equal(
    stateBaseDir({ HOME: "/home/x" }),
    path.join("/home/x", ".local", "state"),
  );
});

test("projectStateDir and callKey are deterministic and namespaced", () => {
  const root = "/root/dev/strimserver";
  const dir = projectStateDir(root, { XDG_STATE_HOME: "/tmp/state" });
  assert.equal(
    dir,
    path.join("/tmp/state", "opencode", "strimserver-release", sha256Hex(root).slice(0, 16)),
  );
  assert.equal(callKey("tool", "call").length, 32);
  assert.equal(callKey("tool", "call"), callKey("tool", "call"));
  assert.notEqual(callKey("tool", "call"), callKey("tool", "other"));
});

test("createCallDir writes a probe and rejects unwritable paths", () => {
  const base = mkdtempSync(path.join(tmpdir(), "strimserver-state-"));
  const dir = createCallDir("/root/dev/strimserver", "tool", "call-1", {
    XDG_STATE_HOME: base,
  });
  assert.ok(existsSync(dir));
  const blocker = path.join(base, "blocked");
  writeFileSync(blocker, "not a dir");
  assert.throws(
    () => ensureWritableDir(path.join(blocker, "child")),
    /state directory is not writable/,
  );
});

test("writeJsonAtomic and readJsonFile round-trip", () => {
  const dir = mkdtempSync(path.join(tmpdir(), "strimserver-state-json-"));
  const file = path.join(dir, "state.json");
  writeJsonAtomic(file, { a: 1, b: "two" });
  assert.deepEqual(readJsonFile(file), { a: 1, b: "two" });
  writeFileSync(file, "not json");
  assert.equal(readJsonFile(file), undefined);
});

test("pruneOldCalls removes old inactive calls, keeps recent and live calls", () => {
  const base = mkdtempSync(path.join(tmpdir(), "strimserver-prune-"));
  const env = { XDG_STATE_HOME: base };
  const root = "/root/dev/strimserver";
  const projectDir = projectStateDir(root, env);
  mkdirSync(projectDir, { recursive: true });
  const old = new Date(Date.now() - 8 * 24 * 60 * 60 * 1000);
  const setup = (name: string, state: object | undefined, oldTime: boolean) => {
    const dir = path.join(projectDir, name);
    mkdirSync(dir, { recursive: true });
    if (state) writeJsonAtomic(path.join(dir, "state.json"), state);
    if (oldTime) utimesSync(dir, old, old);
    return dir;
  };
  const current = setup("current", { status: "succeeded" }, true);
  const oldInactive = setup("old-inactive", { status: "succeeded" }, true);
  const oldLive = setup(
    "old-live",
    {
      status: "running",
      steps: [{ status: "running", pid: process.pid }],
    },
    true,
  );
  const recent = setup("recent", { status: "succeeded" }, false);
  pruneOldCalls(root, current, env);
  assert.ok(existsSync(current));
  assert.ok(!existsSync(oldInactive));
  assert.ok(existsSync(oldLive));
  assert.ok(existsSync(recent));
});
