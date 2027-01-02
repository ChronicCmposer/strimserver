import { existsSync, readFileSync } from "node:fs";
import path from "node:path";

export interface PlanStep {
  key: string;
  label: string;
  command: string;
  args: string[];
  allowFailure?: boolean;
}

export interface DeployConfig {
  releaseTargets: string[];
  releaseConfig: string;
}

export function parseEnvFile(text: string): Record<string, string> {
  const values: Record<string, string> = {};
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (line === "" || line.startsWith("#")) continue;
    const equals = line.indexOf("=");
    if (equals <= 0) continue;
    const key = line.slice(0, equals).trim();
    let value = line.slice(equals + 1).trim();
    if (
      value.length >= 2 &&
      ((value.startsWith('"') && value.endsWith('"')) ||
        (value.startsWith("'") && value.endsWith("'")))
    ) {
      value = value.slice(1, -1);
    }
    values[key] = value;
  }
  return values;
}

export function readDeployConfig(root: string): DeployConfig {
  const envPath = path.join(root, "deploy", "aws", ".env");
  if (!existsSync(envPath)) {
    throw new Error(`missing deploy configuration: ${envPath}`);
  }
  const values = parseEnvFile(readFileSync(envPath, "utf8"));
  const rawTargets = values.RELEASE_TARGETS?.trim() ?? "";
  if (rawTargets === "") {
    throw new Error(`missing RELEASE_TARGETS in ${envPath}`);
  }
  const releaseTargets = rawTargets
    .split(",")
    .map((target) => target.trim())
    .filter((target) => target.length > 0);
  if (releaseTargets.length === 0) {
    throw new Error(`RELEASE_TARGETS in ${envPath} is empty`);
  }
  const releaseConfig = values.BAZEL_RELEASE_CONFIG?.trim() ?? "";
  if (releaseConfig === "") {
    throw new Error(`missing BAZEL_RELEASE_CONFIG in ${envPath}`);
  }
  if (!/^[A-Za-z0-9_.-]+$/.test(releaseConfig)) {
    throw new Error(`invalid BAZEL_RELEASE_CONFIG value: ${releaseConfig}`);
  }
  return { releaseTargets, releaseConfig };
}

export function resolveS3Env(ambient: NodeJS.ProcessEnv = process.env): {
  bucket: string;
  region: string;
} {
  const bucket = ambient.STRIMSERVER_S3_BUCKET?.trim() || "strimserver.cvbn.cc";
  const region = ambient.STRIMSERVER_S3_REGION?.trim() || "us-east-2";
  return { bucket, region };
}

export function workspaceStatusBinary(root: string): string {
  return path.join(
    root,
    "bazel-bin",
    "third_party",
    "workspace-tools",
    "workspace_status",
  );
}

export function needsWorkspaceStatusBootstrap(root: string): boolean {
  return !existsSync(workspaceStatusBinary(root));
}

export function planBump(level: "major" | "minor" | "patch" = "patch"): PlanStep[] {
  return [
    {
      key: "bump",
      label: `bump version (${level})`,
      command: "bazel",
      args: ["run", "//:bump_version", "--", level],
    },
  ];
}

export function planReleaseBuild(
  root: string,
  ambient: NodeJS.ProcessEnv = process.env,
): PlanStep[] {
  const config = readDeployConfig(root);
  const s3 = resolveS3Env(ambient);
  const steps: PlanStep[] = [];
  if (needsWorkspaceStatusBootstrap(root)) {
    steps.push({
      key: "bootstrap-workspace-status",
      label: "bootstrap workspace_status",
      command: "bazel",
      args: [
        "build",
        "--workspace_status_command=/bin/true",
        "//third_party/workspace-tools:workspace_status",
      ],
    });
  }
  steps.push({
    key: "build",
    label: "build release targets",
    command: "bazel",
    args: [
      "build",
      `--config=${config.releaseConfig}`,
      "--remote_download_outputs=toplevel",
      `--repo_env=STRIMSERVER_S3_BUCKET=${s3.bucket}`,
      `--repo_env=STRIMSERVER_S3_REGION=${s3.region}`,
      ...config.releaseTargets,
    ],
  });
  return steps;
}

export function planReleaseDeploy(
  root: string,
  ambient: NodeJS.ProcessEnv = process.env,
): PlanStep[] {
  const config = readDeployConfig(root);
  const steps = planReleaseBuild(root, ambient);
  steps.push({
    key: "deploy",
    label: "deploy stackctl",
    command: "bazel",
    args: [
      "run",
      `--config=${config.releaseConfig}`,
      "//deploy/aws:stackctl",
      "--",
      "-y",
      "deploy",
    ],
  });
  return steps;
}

export function findRepoRoot(start: string): string {
  let current = path.resolve(start);
  for (;;) {
    if (
      existsSync(path.join(current, ".git")) &&
      existsSync(path.join(current, "MODULE.bazel"))
    ) {
      return current;
    }
    const parent = path.dirname(current);
    if (parent === current) break;
    current = parent;
  }
  current = path.resolve(start);
  for (;;) {
    if (existsSync(path.join(current, ".git"))) return current;
    const parent = path.dirname(current);
    if (parent === current) break;
    current = parent;
  }
  return path.resolve(start);
}
