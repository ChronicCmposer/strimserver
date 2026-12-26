import { spawn } from "node:child_process";
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readdirSync,
  readSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import type { PlanStep } from "./config.ts";
import {
  STATE_FORMAT,
  createCallDir,
  pruneOldCalls,
  readJsonFile,
  writeJsonAtomic,
} from "./state.ts";

export const OUTPUT_TAIL_BYTES = 16 * 1024;
export const STEP_TAIL_BYTES = 4 * 1024;
export const RUN_STATE_FORMAT = 1;

export type StepStatus =
  | "pending"
  | "running"
  | "completed"
  | "failed"
  | "cancelled";

export interface StepState extends PlanStep {
  index: number;
  status: StepStatus;
  pid?: number;
  startedAt?: string;
  finishedAt?: string;
  exitCode?: number;
  exitFile?: string;
  stdoutStart?: number;
  stderrStart?: number;
  stdoutEnd?: number;
  stderrEnd?: number;
  env?: Record<string, string>;
}

export interface JobState {
  format: number;
  tool: string;
  root: string;
  jobDir: string;
  createdAt: string;
  status: "running" | "succeeded" | "failed" | "cancelled";
  currentStep: number;
  steps: StepState[];
  finishedAt?: string;
}

export interface StepResult {
  index: number;
  key: string;
  label: string;
  command: string;
  args: string[];
  status: StepStatus;
  exitCode?: number;
  startedAt?: string;
  finishedAt?: string;
  stdoutTail: string;
  stderrTail: string;
}

export interface JobResult {
  format: number;
  tool: string;
  root: string;
  jobDir: string;
  status: "succeeded" | "failed" | "cancelled";
  exitCode: number;
  createdAt: string;
  finishedAt?: string;
  stdoutTail: string;
  stderrTail: string;
  steps: StepResult[];
}

export interface DurableJobData {
  format: number;
  jobDir: string;
}

export interface PollSnapshot {
  done: boolean;
  state: JobState;
  result?: JobResult;
  currentLabel?: string;
  elapsedMs: number;
}

function stateFile(jobDir: string): string {
  return path.join(jobDir, "state.json");
}

function resultFile(jobDir: string): string {
  return path.join(jobDir, "result.json");
}

function stdoutFile(jobDir: string): string {
  return path.join(jobDir, "stdout.log");
}

function stderrFile(jobDir: string): string {
  return path.join(jobDir, "stderr.log");
}

function sleepSync(ms: number): void {
  try {
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
  } catch {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      // deliberate fallback
    }
  }
}

function processAlive(pid: number): boolean {
  if (!pid || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException)?.code === "EPERM";
  }
}

function groupAlive(pid: number): boolean {
  if (!pid || pid <= 0) return false;
  try {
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
      const state = fields[0];
      const pgrp = Number.parseInt(fields[2] ?? "", 10);
      if (pgrp === pid && state !== "Z" && state !== "X") return true;
    }
    return false;
  } catch {
    try {
      process.kill(-pid, 0);
      return true;
    } catch (error) {
      return (error as NodeJS.ErrnoException)?.code === "EPERM";
    }
  }
}

function readExitCode(file: string | undefined): number | undefined {
  if (!file || !existsSync(file)) return undefined;
  try {
    const text = readFileSync(file, "utf8").trim();
    if (text === "" || !/^-?\d+$/.test(text)) return undefined;
    const value = Number.parseInt(text, 10);
    return Number.isFinite(value) ? value : undefined;
  } catch {
    return undefined;
  }
}

function fileSize(file: string): number {
  try {
    return statSync(file).size;
  } catch {
    return 0;
  }
}

function readRangeTail(
  file: string,
  start: number,
  end: number,
  maxBytes: number,
): string {
  try {
    const info = statSync(file);
    const boundedEnd = Math.min(end, info.size);
    const boundedStart = Math.min(start, boundedEnd);
    const available = boundedEnd - boundedStart;
    if (available <= 0) return "";
    const length = Math.min(available, maxBytes);
    const offset = boundedEnd - length;
    const fd = openSync(file, "r");
    try {
      const buffer = Buffer.alloc(length);
      const read = readSync(fd, buffer, 0, length, offset);
      return buffer.subarray(0, read).toString("utf8");
    } finally {
      closeSync(fd);
    }
  } catch {
    return "";
  }
}

function readFileTail(file: string, maxBytes: number): string {
  const size = fileSize(file);
  return readRangeTail(file, 0, size, maxBytes);
}

function ensureLogFiles(jobDir: string): void {
  for (const file of [stdoutFile(jobDir), stderrFile(jobDir)]) {
    if (!existsSync(file)) writeFileSync(file, "");
  }
}

function buildState(
  tool: string,
  root: string,
  jobDir: string,
  steps: PlanStep[],
): JobState {
  return {
    format: STATE_FORMAT,
    tool,
    root,
    jobDir,
    createdAt: new Date().toISOString(),
    status: "running",
    currentStep: 0,
    steps: steps.map((step, index) => ({
      ...step,
      index,
      status: "pending",
    })),
  };
}

function launchStep(jobDir: string, state: JobState, index: number): void {
  const step = state.steps[index];
  if (!step) throw new Error(`missing step index ${index}`);
  ensureLogFiles(jobDir);
  const stepDir = path.join(jobDir, "steps", String(index));
  mkdirSync(stepDir, { recursive: true });
  const exitFile = path.join(stepDir, "exit");
  rmSync(exitFile, { force: true });
  const stdoutPath = stdoutFile(jobDir);
  const stderrPath = stderrFile(jobDir);
  const stdoutStart = fileSize(stdoutPath);
  const stderrStart = fileSize(stderrPath);
  const outFd = openSync(stdoutPath, "a");
  const errFd = openSync(stderrPath, "a");
  try {
    const script = '"$@"; rc=$?; printf "%s" "$rc" > "$0"; exit "$rc"';
    const child = spawn(
      "/bin/sh",
      ["-c", script, exitFile, step.command, ...step.args],
      {
        cwd: state.root,
        env: { ...process.env, ...(step.env ?? {}) },
        detached: true,
        stdio: ["ignore", outFd, errFd],
      },
    );
    child.on("error", () => {});
    if (!child.pid) throw new Error(`cannot spawn ${step.command}`);
    child.unref();
    step.status = "running";
    step.pid = child.pid;
    step.startedAt = new Date().toISOString();
    step.stdoutStart = stdoutStart;
    step.stderrStart = stderrStart;
    step.exitFile = exitFile;
    state.currentStep = index;
    writeJsonAtomic(stateFile(jobDir), state);
  } finally {
    closeSync(outFd);
    closeSync(errFd);
  }
}

function resultFromState(jobDir: string, state: JobState): JobResult {
  ensureLogFiles(jobDir);
  const stdoutPath = stdoutFile(jobDir);
  const stderrPath = stderrFile(jobDir);
  const failedStep = state.steps.find(
    (step) => step.status === "failed" && !step.allowFailure,
  );
  const lastWithExit = [...state.steps]
    .reverse()
    .find((step) => step.exitCode !== undefined);
  const exitCode =
    failedStep?.exitCode !== undefined
      ? failedStep.exitCode
      : lastWithExit?.exitCode ?? 0;
  const steps: StepResult[] = state.steps.map((step) => {
    const hasRange =
      step.stdoutStart !== undefined && step.stdoutEnd !== undefined;
    const stderrRange =
      step.stderrStart !== undefined && step.stderrEnd !== undefined;
    return {
      index: step.index,
      key: step.key,
      label: step.label,
      command: step.command,
      args: step.args,
      status: step.status,
      exitCode: step.exitCode,
      startedAt: step.startedAt,
      finishedAt: step.finishedAt,
      stdoutTail: hasRange
        ? readRangeTail(
            stdoutPath,
            step.stdoutStart!,
            step.stdoutEnd!,
            STEP_TAIL_BYTES,
          )
        : "",
      stderrTail: stderrRange
        ? readRangeTail(
            stderrPath,
            step.stderrStart!,
            step.stderrEnd!,
            STEP_TAIL_BYTES,
          )
        : "",
    };
  });
  const result: JobResult = {
    format: RUN_STATE_FORMAT,
    tool: state.tool,
    root: state.root,
    jobDir,
    status:
      state.status === "running"
        ? "failed"
        : (state.status as JobResult["status"]),
    exitCode,
    createdAt: state.createdAt,
    finishedAt: state.finishedAt,
    stdoutTail: readFileTail(stdoutPath, OUTPUT_TAIL_BYTES),
    stderrTail: readFileTail(stderrPath, OUTPUT_TAIL_BYTES),
    steps,
  };
  writeJsonAtomic(resultFile(jobDir), result);
  return result;
}

function finalizeStep(
  jobDir: string,
  state: JobState,
  step: StepState,
  exitCode: number,
): void {
  step.exitCode = exitCode;
  step.finishedAt = new Date().toISOString();
  step.stdoutEnd = fileSize(stdoutFile(jobDir));
  step.stderrEnd = fileSize(stderrFile(jobDir));
  step.status = exitCode === 0 || step.allowFailure ? "completed" : "failed";
}

function advanceJob(jobDir: string, state: JobState): PollSnapshot {
  const nextIndex = state.currentStep + 1;
  if (nextIndex >= state.steps.length) {
    state.status = "succeeded";
    state.finishedAt = new Date().toISOString();
    const result = resultFromState(jobDir, state);
    writeJsonAtomic(stateFile(jobDir), state);
    return {
      done: true,
      state,
      result,
      elapsedMs: Date.now() - Date.parse(state.createdAt),
    };
  }
  state.currentStep = nextIndex;
  writeJsonAtomic(stateFile(jobDir), state);
  launchStep(jobDir, state, nextIndex);
  return {
    done: false,
    state,
    currentLabel: state.steps[nextIndex]?.label,
    elapsedMs: Date.now() - Date.parse(state.createdAt),
  };
}

export function readJobState(jobDir: string): JobState {
  const state = readJsonFile<JobState>(stateFile(jobDir));
  if (!state) throw new Error(`missing job state: ${stateFile(jobDir)}`);
  if (state.format !== STATE_FORMAT) {
    throw new Error(`unsupported job state format in ${stateFile(jobDir)}`);
  }
  return state;
}

export function startJob(options: {
  tool: string;
  root: string;
  callId: string;
  steps: PlanStep[];
  env?: NodeJS.ProcessEnv;
}): DurableJobData {
  if (options.steps.length === 0) {
    throw new Error("cannot start a job with no steps");
  }
  const jobDir = createCallDir(
    options.root,
    options.tool,
    options.callId,
    options.env,
  );
  const existing = readJsonFile<JobState>(stateFile(jobDir));
  if (existing) {
    if (existing.format !== STATE_FORMAT) {
      throw new Error(`unsupported existing job state in ${jobDir}`);
    }
    return { format: RUN_STATE_FORMAT, jobDir };
  }
  pruneOldCalls(options.root, jobDir, options.env);
  const state = buildState(options.tool, options.root, jobDir, options.steps);
  writeJsonAtomic(stateFile(jobDir), state);
  try {
    launchStep(jobDir, state, 0);
  } catch (error) {
    state.status = "failed";
    state.finishedAt = new Date().toISOString();
    state.steps[0].status = "failed";
    state.steps[0].exitCode = -1;
    resultFromState(jobDir, state);
    writeJsonAtomic(stateFile(jobDir), state);
    throw error;
  }
  return { format: RUN_STATE_FORMAT, jobDir };
}

export function pollJob(jobDir: string): PollSnapshot {
  const state = readJobState(jobDir);
  if (state.status !== "running") {
    const existing = readJsonFile<JobResult>(resultFile(jobDir));
    if (existing) {
      return {
        done: true,
        state,
        result: existing,
        elapsedMs: Date.now() - Date.parse(state.createdAt),
      };
    }
    const result = resultFromState(jobDir, state);
    return {
      done: true,
      state,
      result,
      elapsedMs: Date.now() - Date.parse(state.createdAt),
    };
  }
  const step = state.steps[state.currentStep];
  if (!step) {
    state.status = "failed";
    state.finishedAt = new Date().toISOString();
    const result = resultFromState(jobDir, state);
    writeJsonAtomic(stateFile(jobDir), state);
    return {
      done: true,
      state,
      result,
      elapsedMs: Date.now() - Date.parse(state.createdAt),
    };
  }
  if (step.status === "pending") {
    launchStep(jobDir, state, state.currentStep);
    return {
      done: false,
      state,
      currentLabel: step.label,
      elapsedMs: Date.now() - Date.parse(state.createdAt),
    };
  }
  if (step.status === "completed") {
    return advanceJob(jobDir, state);
  }
  if (step.status === "failed" || step.status === "cancelled") {
    state.status = step.status === "cancelled" ? "cancelled" : "failed";
    state.finishedAt = new Date().toISOString();
    const result = resultFromState(jobDir, state);
    writeJsonAtomic(stateFile(jobDir), state);
    return {
      done: true,
      state,
      result,
      elapsedMs: Date.now() - Date.parse(state.createdAt),
    };
  }
  const exitCode = readExitCode(step.exitFile);
  if (exitCode !== undefined) {
    finalizeStep(jobDir, state, step, exitCode);
    writeJsonAtomic(stateFile(jobDir), state);
    if (step.status === "failed") {
      state.status = "failed";
      state.finishedAt = new Date().toISOString();
      const result = resultFromState(jobDir, state);
      writeJsonAtomic(stateFile(jobDir), state);
      return {
        done: true,
        state,
        result,
        elapsedMs: Date.now() - Date.parse(state.createdAt),
      };
    }
    return advanceJob(jobDir, state);
  }
  if (!processAlive(step.pid ?? 0)) {
    const retryExit = readExitCode(step.exitFile);
    if (retryExit !== undefined) {
      finalizeStep(jobDir, state, step, retryExit);
      writeJsonAtomic(stateFile(jobDir), state);
      if (step.status === "failed") {
        state.status = "failed";
        state.finishedAt = new Date().toISOString();
        const result = resultFromState(jobDir, state);
        writeJsonAtomic(stateFile(jobDir), state);
        return {
          done: true,
          state,
          result,
          elapsedMs: Date.now() - Date.parse(state.createdAt),
        };
      }
      return advanceJob(jobDir, state);
    }
    step.status = "failed";
    step.finishedAt = new Date().toISOString();
    step.exitCode = -1;
    step.stdoutEnd = fileSize(stdoutFile(jobDir));
    step.stderrEnd = fileSize(stderrFile(jobDir));
    state.status = "failed";
    state.finishedAt = new Date().toISOString();
    const result = resultFromState(jobDir, state);
    writeJsonAtomic(stateFile(jobDir), state);
    return {
      done: true,
      state,
      result,
      elapsedMs: Date.now() - Date.parse(state.createdAt),
    };
  }
  return {
    done: false,
    state,
    currentLabel: step.label,
    elapsedMs: Date.now() - Date.parse(state.createdAt),
  };
}

function signalStepGroup(pid: number, signal: NodeJS.Signals): void {
  try {
    process.kill(-pid, signal);
    return;
  } catch {
    try {
      process.kill(pid, signal);
    } catch {
      return;
    }
  }
}

export function cancelJob(jobDir: string): void {
  const state = readJobState(jobDir);
  if (state.status !== "running") return;
  const step = state.steps[state.currentStep];
  if (step && step.status === "running" && step.pid && step.pid > 0) {
    signalStepGroup(step.pid, "SIGTERM");
    for (let attempt = 0; attempt < 20 && groupAlive(step.pid); attempt++) {
      sleepSync(100);
    }
    if (groupAlive(step.pid)) signalStepGroup(step.pid, "SIGKILL");
    for (let attempt = 0; attempt < 5 && groupAlive(step.pid); attempt++) {
      sleepSync(100);
    }
    step.status = "cancelled";
    step.finishedAt = new Date().toISOString();
    step.stdoutEnd = fileSize(stdoutFile(jobDir));
    step.stderrEnd = fileSize(stderrFile(jobDir));
    const exitCode = readExitCode(step.exitFile);
    if (exitCode !== undefined) step.exitCode = exitCode;
  }
  state.status = "cancelled";
  state.finishedAt = new Date().toISOString();
  resultFromState(jobDir, state);
  writeJsonAtomic(stateFile(jobDir), state);
}

export function readJobResult(jobDir: string): JobResult | undefined {
  return readJsonFile<JobResult>(resultFile(jobDir));
}

export function stepStderrTail(jobDir: string, index: number): string {
  const state = readJobState(jobDir);
  const step = state.steps[index];
  if (!step) return "";
  const start = step.stderrStart ?? 0;
  const end = step.stderrEnd ?? fileSize(stderrFile(jobDir));
  return readRangeTail(stderrFile(jobDir), start, end, STEP_TAIL_BYTES);
}

export { sleepSync };
