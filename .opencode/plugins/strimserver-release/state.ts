import { createHash } from "node:crypto";
import {
  accessSync,
  constants,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";

export const STATE_FORMAT = 1;
export const PRUNE_AGE_MS = 7 * 24 * 60 * 60 * 1000;

export function sha256Hex(value: string): string {
  return createHash("sha256").update(value).digest("hex");
}

export function stateBaseDir(ambient: NodeJS.ProcessEnv = process.env): string {
  const xdg = ambient.XDG_STATE_HOME?.trim();
  if (xdg) return path.resolve(xdg);
  const home = ambient.HOME?.trim() || os.homedir();
  return path.join(home, ".local", "state");
}

export function projectStateDir(
  root: string,
  ambient: NodeJS.ProcessEnv = process.env,
): string {
  const hash = sha256Hex(path.resolve(root)).slice(0, 16);
  return path.join(
    stateBaseDir(ambient),
    "opencode",
    "strimserver-release",
    hash,
  );
}

export function callKey(tool: string, callId: string): string {
  return sha256Hex(`${tool}:${callId}`).slice(0, 32);
}

export function ensureWritableDir(dir: string): void {
  try {
    mkdirSync(dir, { recursive: true });
    accessSync(dir, constants.W_OK | constants.X_OK);
    const probe = path.join(dir, `.write-probe-${process.pid}`);
    writeFileSync(probe, "ok");
    rmSync(probe, { force: true });
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(`state directory is not writable: ${dir} (${detail})`);
  }
}

export function createCallDir(
  root: string,
  tool: string,
  callId: string,
  ambient: NodeJS.ProcessEnv = process.env,
): string {
  const dir = path.join(
    projectStateDir(root, ambient),
    callKey(tool, callId),
  );
  ensureWritableDir(dir);
  return dir;
}

export function writeJsonAtomic(file: string, value: unknown): void {
  const temporary = `${file}.${process.pid}.tmp`;
  writeFileSync(temporary, JSON.stringify(value, null, 2));
  renameSync(temporary, file);
}

export function readJsonFile<T>(file: string): T | undefined {
  if (!existsSync(file)) return undefined;
  try {
    return JSON.parse(readFileSync(file, "utf8")) as T;
  } catch {
    return undefined;
  }
}

export function pruneOldCalls(
  root: string,
  currentDir: string,
  ambient: NodeJS.ProcessEnv = process.env,
  now = Date.now(),
): void {
  const base = projectStateDir(root, ambient);
  if (!existsSync(base)) return;
  let entries: string[];
  try {
    entries = readdirSync(base);
  } catch {
    return;
  }
  for (const entry of entries) {
    const dir = path.join(base, entry);
    if (dir === currentDir) continue;
    let info;
    try {
      info = statSync(dir);
    } catch {
      continue;
    }
    if (!info.isDirectory()) continue;
    if (now - info.mtimeMs < PRUNE_AGE_MS) continue;
    const stateFile = path.join(dir, "state.json");
    if (existsSync(stateFile)) {
      const state = readJsonFile<{
        status?: string;
        steps?: Array<{ status?: string; pid?: number }>;
      }>(stateFile);
      if (state?.status === "running") {
        const alive = (state.steps ?? []).some((step) => {
          if (step.status !== "running" || !step.pid || step.pid <= 0) {
            return false;
          }
          try {
            process.kill(step.pid, 0);
            return true;
          } catch {
            return false;
          }
        });
        if (alive) continue;
      }
    }
    try {
      rmSync(dir, { recursive: true, force: true });
    } catch {
      continue;
    }
  }
}
