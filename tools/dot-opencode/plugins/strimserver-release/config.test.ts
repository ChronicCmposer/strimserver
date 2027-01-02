import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

import {
  findRepoRoot,
  parseEnvFile,
  planBump,
  planReleaseBuild,
  planReleaseDeploy,
  readDeployConfig,
  resolveS3Env,
} from "./config.ts";

function fixtureRoot(envText?: string): string {
  const root = mkdtempSync(path.join(tmpdir(), "strimserver-config-"));
  if (envText !== undefined) {
    const dir = path.join(root, "deploy", "aws");
    mkdirSync(dir, { recursive: true });
    writeFileSync(path.join(dir, ".env"), envText);
  }
  return root;
}

const ENV = [
  "# comment",
  "RELEASE_TARGETS=//:a, //:b,//:c",
  "BAZEL_RELEASE_CONFIG=release",
  "LOG_SOURCE_SPEC={\"version\":1}",
  "",
].join("\n");

test("parseEnvFile ignores comments and strips matching quotes", () => {
  const parsed = parseEnvFile("A=1\n# B=2\nC='three'\nD=\"four\"\nE=x # y\n");
  assert.deepEqual(parsed, {
    A: "1",
    C: "three",
    D: "four",
    E: "x # y",
  });
});

test("readDeployConfig reads targets and release config", () => {
  const root = fixtureRoot(ENV);
  assert.deepEqual(readDeployConfig(root), {
    releaseTargets: ["//:a", "//:b", "//:c"],
    releaseConfig: "release",
  });
});

test("readDeployConfig rejects missing fields", () => {
  assert.throws(
    () => readDeployConfig(fixtureRoot()),
    /missing deploy configuration/,
  );
  assert.throws(
    () => readDeployConfig(fixtureRoot("BAZEL_RELEASE_CONFIG=release\n")),
    /missing RELEASE_TARGETS/,
  );
  assert.throws(
    () => readDeployConfig(fixtureRoot("RELEASE_TARGETS=//:a\n")),
    /missing BAZEL_RELEASE_CONFIG/,
  );
});

test("resolveS3Env prefers ambient values and falls back to plugin defaults", () => {
  assert.deepEqual(resolveS3Env({}), {
    bucket: "strimserver.cvbn.cc",
    region: "us-east-2",
  });
  assert.deepEqual(
    resolveS3Env({
      STRIMSERVER_S3_BUCKET: " bucket ",
      STRIMSERVER_S3_REGION: " region ",
    }),
    { bucket: "bucket", region: "region" },
  );
});

test("planBump invokes the bump_version wrapper with patch", () => {
  assert.deepEqual(planBump("patch"), [
    {
      key: "bump",
      label: "bump version (patch)",
      command: "bazel",
      args: ["run", "//:bump_version", "--", "patch"],
    },
  ]);
});

test("planReleaseBuild bootstraps workspace_status only when missing and passes S3 repo env", () => {
  const root = fixtureRoot(ENV);
  const plan = planReleaseBuild(root, {
    STRIMSERVER_S3_BUCKET: "custom-bucket",
    STRIMSERVER_S3_REGION: "eu-west-1",
  });
  assert.equal(plan.length, 2);
  assert.equal(plan[0].key, "bootstrap-workspace-status");
  assert.deepEqual(plan[0].args, [
    "build",
    "--workspace_status_command=/bin/true",
    "//third_party/workspace-tools:workspace_status",
  ]);
  assert.equal(plan[1].key, "build");
  assert.deepEqual(plan[1].args, [
    "build",
    "--config=release",
    "--remote_download_outputs=toplevel",
    "--repo_env=STRIMSERVER_S3_BUCKET=custom-bucket",
    "--repo_env=STRIMSERVER_S3_REGION=eu-west-1",
    "//:a",
    "//:b",
    "//:c",
  ]);
  mkdirSync(
    path.join(root, "bazel-bin", "third_party", "workspace-tools"),
    { recursive: true },
  );
  writeFileSync(
    path.join(root, "bazel-bin", "third_party", "workspace-tools", "workspace_status"),
    "",
  );
  const afterBootstrap = planReleaseBuild(root, {});
  assert.equal(afterBootstrap.length, 1);
  assert.deepEqual(afterBootstrap[0].args.slice(0, 5), [
    "build",
    "--config=release",
    "--remote_download_outputs=toplevel",
    "--repo_env=STRIMSERVER_S3_BUCKET=strimserver.cvbn.cc",
    "--repo_env=STRIMSERVER_S3_REGION=us-east-2",
  ]);
});

test("planReleaseDeploy builds everything before the stackctl deploy step", () => {
  const root = fixtureRoot(ENV);
  const plan = planReleaseDeploy(root, {});
  const keys = plan.map((step) => step.key);
  assert.deepEqual(keys, ["bootstrap-workspace-status", "build", "deploy"]);
  assert.deepEqual(plan[plan.length - 1].args, [
    "run",
    "--config=release",
    "//deploy/aws:stackctl",
    "--",
    "-y",
    "deploy",
  ]);
  assert.ok(!plan.some((step) => step.args.includes("--tag")));
});

test("findRepoRoot walks up to the repository root", () => {
  const root = fixtureRoot(ENV);
  mkdirSync(path.join(root, ".git"), { recursive: true });
  writeFileSync(path.join(root, "MODULE.bazel"), "");
  const nested = path.join(root, "a", "b");
  mkdirSync(nested, { recursive: true });
  assert.equal(findRepoRoot(nested), root);
});
