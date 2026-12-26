import type { JobResult, StepResult } from "./runner.ts";

export interface RemotePushOutcome {
  remote: string;
  ok: boolean;
  exitCode: number;
}

export interface CommitOutcome {
  ok: boolean;
  hash: string;
  branch: string;
  remotes: RemotePushOutcome[];
  content: string;
  errorMessage: string;
  metadata: Record<string, unknown>;
}

function stepOutput(step: StepResult | undefined): string {
  if (!step) return "";
  return (step.stdoutTail ?? "").trim();
}

function firstLine(text: string): string {
  const line = text.split(/\r?\n/).find((item) => item.trim() !== "");
  return line?.trim() ?? "";
}

export function commitOutcome(result: JobResult): CommitOutcome {
  const hashStep = result.steps.find((step) => step.key === "commit-hash");
  const hash = firstLine(stepOutput(hashStep));
  const pushSteps = result.steps.filter((step) => step.key.startsWith("push:"));
  const remotes: RemotePushOutcome[] = pushSteps.map((step) => ({
    remote: step.key.slice("push:".length),
    ok: step.status === "completed" && (step.exitCode ?? -1) === 0,
    exitCode: step.exitCode ?? -1,
  }));
  let branch = "";
  for (const step of pushSteps) {
    const refspec = step.args.find((arg) => arg.startsWith("HEAD:"));
    if (refspec) {
      branch = refspec.slice("HEAD:".length);
      break;
    }
  }
  const failedPush = remotes.find((remote) => !remote.ok);
  const failedStep = result.steps.find(
    (step) =>
      step.status !== "completed" ||
      (step.exitCode !== undefined && step.exitCode !== 0 && !step.key.startsWith("push:")),
  );
  const ok = result.status === "succeeded" && !failedPush && !failedStep;
  const metadata: Record<string, unknown> = {
    hash,
    branch,
    remotes,
    status: result.status,
    exitCode: result.exitCode,
    jobDir: result.jobDir,
  };
  if (ok) {
    const pushedTo = remotes.length ? remotes.map((item) => item.remote).join(", ") : "none";
    return {
      ok: true,
      hash,
      branch,
      remotes,
      content: `Committed ${hash || "unknown hash"} on ${branch || "unknown branch"} and pushed to ${pushedTo}.`,
      errorMessage: "",
      metadata,
    };
  }
  const lines: string[] = [];
  lines.push(`commit failed (status ${result.status}, exit ${result.exitCode})`);
  if (hash) lines.push(`commit: ${hash}`);
  if (branch) lines.push(`branch: ${branch}`);
  if (failedStep) {
    lines.push(`failed step: ${failedStep.key} (${failedStep.label})`);
    if (failedStep.stderrTail.trim()) lines.push(failedStep.stderrTail.trim());
    else if (failedStep.stdoutTail.trim()) lines.push(failedStep.stdoutTail.trim());
  }
  if (failedPush) {
    const step = pushSteps.find((item) => item.key === `push:${failedPush.remote}`);
    lines.push(
      `push to ${failedPush.remote} failed (exit ${failedPush.exitCode}): ${(step?.stderrTail ?? "").trim() || "no stderr output"}`,
    );
    const succeeded = remotes.filter((remote) => remote.ok).map((remote) => remote.remote);
    if (succeeded.length) lines.push(`pushed to: ${succeeded.join(", ")}`);
  }
  const message = lines.join("\n");
  return {
    ok: false,
    hash,
    branch,
    remotes,
    content: message,
    errorMessage: message,
    metadata,
  };
}

export interface JobOutcome {
  ok: boolean;
  content: string;
  metadata: Record<string, unknown>;
}

export function formatJobOutcome(result: JobResult, title: string): JobOutcome {
  const ok = result.status === "succeeded";
  const lines: string[] = [];
  lines.push(
    `${title} ${result.status} (exit ${result.exitCode})`,
  );
  lines.push(`logs: ${result.jobDir}`);
  for (const step of result.steps) {
    const exit = step.exitCode === undefined ? "no exit code" : `exit ${step.exitCode}`;
    lines.push(`- ${step.label}: ${step.status} (${exit})`);
  }
  if (result.stdoutTail.trim() !== "") {
    lines.push("stdout tail:");
    lines.push(result.stdoutTail.trimEnd());
  }
  if (result.stderrTail.trim() !== "") {
    lines.push("stderr tail:");
    lines.push(result.stderrTail.trimEnd());
  }
  if (result.stdoutTail.trim() === "" && result.stderrTail.trim() === "") {
    lines.push("(no stdout/stderr output)");
  }
  const metadata: Record<string, unknown> = {
    status: result.status,
    exitCode: result.exitCode,
    jobDir: result.jobDir,
    steps: result.steps.map((step) => ({
      index: step.index,
      key: step.key,
      label: step.label,
      status: step.status,
      exitCode: step.exitCode,
    })),
  };
  return { ok, content: lines.join("\n"), metadata };
}
