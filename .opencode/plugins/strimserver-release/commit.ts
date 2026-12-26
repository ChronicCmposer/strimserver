import { spawnSync } from "node:child_process";
import type { PlanStep } from "./config.ts";

export interface CommitPlan {
  branch: string;
  remotes: string[];
  steps: PlanStep[];
}

function trimOutput(value: string | null | undefined): string {
  return (value ?? "").trim();
}

function runGit(root: string, args: string[]): {
  status: number;
  stdout: string;
  stderr: string;
} {
  const result = spawnSync("git", args, {
    cwd: root,
    env: process.env,
    encoding: "utf8",
    maxBuffer: 8 * 1024 * 1024,
  });
  if (result.error) {
    throw new Error(`cannot run git: ${result.error.message}`);
  }
  return {
    status: result.status ?? -1,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
}

export function planCommit(root: string, message: string): CommitPlan {
  if (message.trim() === "") {
    throw new Error("commit message must not be empty");
  }
  const status = runGit(root, ["status", "--porcelain"]);
  if (status.status !== 0) {
    throw new Error(
      `git status failed: ${trimOutput(status.stderr) || `exit ${status.status}`}`,
    );
  }
  if (trimOutput(status.stdout) === "") {
    throw new Error("nothing to commit: working tree is clean");
  }
  const branchResult = runGit(root, ["symbolic-ref", "--quiet", "--short", "HEAD"]);
  if (branchResult.status !== 0) {
    throw new Error(
      `cannot commit from detached HEAD: ${trimOutput(branchResult.stderr) || "not on a branch"}`,
    );
  }
  const branch = trimOutput(branchResult.stdout);
  if (branch === "") {
    throw new Error("cannot determine current branch");
  }
  const remotesResult = runGit(root, ["remote"]);
  if (remotesResult.status !== 0) {
    throw new Error(
      `cannot list git remotes: ${trimOutput(remotesResult.stderr) || `exit ${remotesResult.status}`}`,
    );
  }
  const remotes = remotesResult.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
    .sort();
  if (remotes.length === 0) {
    throw new Error("no configured git remotes; add at least one remote first");
  }
  const steps: PlanStep[] = [
    {
      key: "add",
      label: "stage all changes",
      command: "git",
      args: ["add", "-A"],
    },
    {
      key: "commit",
      label: "commit changes",
      command: "git",
      args: ["commit", "-m", message],
    },
    {
      key: "commit-hash",
      label: "read commit hash",
      command: "git",
      args: ["rev-parse", "HEAD"],
    },
    ...remotes.map(
      (remote): PlanStep => ({
        key: `push:${remote}`,
        label: `push to ${remote}`,
        command: "git",
        args: ["push", remote, `HEAD:${branch}`],
        allowFailure: true,
      }),
    ),
  ];
  return { branch, remotes, steps };
}
