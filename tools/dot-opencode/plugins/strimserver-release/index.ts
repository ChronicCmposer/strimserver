import { Plugin, Tool } from "@opencode/plugin/effect";
import { Effect, Schema } from "effect";
import { findRepoRoot, planBump, planReleaseBuild, planReleaseDeploy } from "./config.ts";
import { planCommit } from "./commit.ts";
import { commitOutcome, formatJobOutcome } from "./outcome.ts";
import type { JobResult } from "./runner.ts";
import {
  cancelJob,
  pollJob,
  startJob,
} from "./runner.ts";

const TOOL_PREFIX = "strimserver";

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

function attempt<A>(label: string, run: () => A) {
  return Effect.try({
    try: run,
    catch: (error) =>
      new Tool.Error({ message: `${label}: ${errorMessage(error)}` }),
  });
}

function finishGeneric(result: JobResult, title: string) {
  const outcome = formatJobOutcome(result, title);
  if (!outcome.ok) {
    return Effect.fail(
      new Tool.Error({ message: outcome.content, metadata: outcome.metadata }),
    );
  }
  return Effect.succeed({
    content: outcome.content,
    metadata: outcome.metadata,
  });
}

function finishCommit(result: JobResult) {
  const outcome = commitOutcome(result);
  if (!outcome.ok) {
    return Effect.fail(
      new Tool.Error({
        message: outcome.errorMessage,
        metadata: outcome.metadata,
      }),
    );
  }
  return Effect.succeed({
    content: outcome.content,
    metadata: outcome.metadata,
  });
}

function waitForJob(
  jobDir: string,
  context: any,
  toolName: string,
  title: string,
  finish: (result: JobResult) => Effect.Effect<any, Tool.Error>,
) {
  return Effect.gen(function* () {
    let lastProgress = 0;
    for (;;) {
      const snapshot = yield* attempt(`poll ${toolName}`, () =>
        pollJob(jobDir),
      );
      if (snapshot.done && snapshot.result) {
        return yield* finish(snapshot.result);
      }
      const now = Date.now();
      if (now - lastProgress >= 1000) {
        lastProgress = now;
        yield* context
          .progress({
            tool: toolName,
            step: snapshot.currentLabel ?? `step ${snapshot.state.currentStep + 1}`,
            elapsedMs: snapshot.elapsedMs,
          })
          .pipe(Effect.ignore);
      }
      yield* Effect.sleep(250);
    }
  });
}

const noInput = Schema.Struct({});
const commitInput = Schema.Struct({ message: Schema.String });

export default Plugin.define({
  id: "strimserver-release",
  effect: Effect.fn(function* (ctx) {
    const root = findRepoRoot(
      ctx.location?.directory ?? process.cwd(),
    );

    yield* ctx.tool.transform((editor) => {
      editor.add({
        name: "strimserver_commit",
        description:
          "Commit all working tree modifications and push the current branch to every configured git remote without force. Use this tool for committing/pushing instead of inspecting git commands. Fails on a clean tree; returns the commit hash and per-remote push results.",
        input: commitInput,
        options: { codemode: true },
        execute: Tool.durable({
          start: (input: { message: string }, context) =>
            Effect.gen(function* () {
              const plan = yield* attempt("prepare commit", () =>
                planCommit(root, input.message),
              );
              return yield* attempt("start commit", () =>
                startJob({
                  tool: "strimserver_commit",
                  root,
                  callId: context.id,
                  steps: plan.steps,
                }),
              );
            }),
          wait: (data: { format: number; jobDir: string }, context) =>
            waitForJob(
              data.jobDir,
              context,
              "strimserver_commit",
              "commit",
              finishCommit,
            ),
          cancel: (data: { format: number; jobDir: string }) =>
            attempt("cancel commit", () => cancelJob(data.jobDir)),
        }),
      });

      editor.add({
        name: "strimserver_bump_patch",
        description:
          "Create and push the next patch version tag (vX.Y.Z) using bazel run //:bump_version -- patch (thin wrapper around the pinned workspace-tools bump_version, supplying --branch dev --message-prefix strimserver). Requires branch dev, a clean tree, remotes synced with local HEAD, and the latest tag reachable from HEAD.",
        input: noInput,
        options: { codemode: true },
        execute: Tool.durable({
          start: (_input: Record<string, never>, context) =>
            Effect.gen(function* () {
              const steps = yield* attempt("prepare patch bump", () =>
                planBump("patch"),
              );
              return yield* attempt("start patch bump", () =>
                startJob({
                  tool: "strimserver_bump_patch",
                  root,
                  callId: context.id,
                  steps,
                }),
              );
            }),
          wait: (data: { format: number; jobDir: string }, context) =>
            waitForJob(
              data.jobDir,
              context,
              "strimserver_bump_patch",
              "patch bump",
              (result) => finishGeneric(result, "patch bump"),
            ),
          cancel: (data: { format: number; jobDir: string }) =>
            attempt("cancel patch bump", () => cancelJob(data.jobDir)),
        }),
      });

      editor.add({
        name: "strimserver_release_build",
        description:
          "Build all RELEASE_TARGETS from deploy/aws/.env with the configured BAZEL_RELEASE_CONFIG using bazel build, passing the strimserver S3 environment via --repo_env. Use this tool instead of searching the repository for release build commands.",
        input: noInput,
        options: { codemode: true },
        execute: Tool.durable({
          start: (_input: Record<string, never>, context) =>
            Effect.gen(function* () {
              const steps = yield* attempt("prepare release build", () =>
                planReleaseBuild(root),
              );
              return yield* attempt("start release build", () =>
                startJob({
                  tool: "strimserver_release_build",
                  root,
                  callId: context.id,
                  steps,
                }),
              );
            }),
          wait: (data: { format: number; jobDir: string }, context) =>
            waitForJob(
              data.jobDir,
              context,
              "strimserver_release_build",
              "release build",
              (result) => finishGeneric(result, "release build"),
            ),
          cancel: (data: { format: number; jobDir: string }) =>
            attempt("cancel release build", () => cancelJob(data.jobDir)),
        }),
      });

      editor.add({
        name: "strimserver_release_deploy",
        description:
          "Build all RELEASE_TARGETS in the release config first, then run bazel run --config=<config> //deploy/aws:stackctl -- -y deploy. This is the complete deploy operation; use this tool instead of searching the repository for deploy commands.",
        input: noInput,
        options: { codemode: true },
        execute: Tool.durable({
          start: (_input: Record<string, never>, context) =>
            Effect.gen(function* () {
              const steps = yield* attempt("prepare release deploy", () =>
                planReleaseDeploy(root),
              );
              return yield* attempt("start release deploy", () =>
                startJob({
                  tool: "strimserver_release_deploy",
                  root,
                  callId: context.id,
                  steps,
                }),
              );
            }),
          wait: (data: { format: number; jobDir: string }, context) =>
            waitForJob(
              data.jobDir,
              context,
              "strimserver_release_deploy",
              "release deploy",
              (result) => finishGeneric(result, "release deploy"),
            ),
          cancel: (data: { format: number; jobDir: string }) =>
            attempt("cancel release deploy", () => cancelJob(data.jobDir)),
        }),
      });
    });
  }),
});
