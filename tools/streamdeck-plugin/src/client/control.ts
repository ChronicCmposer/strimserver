import { formatError, loadClientContext, redactSecrets, type ClientContext } from "./config";
import { requestHttps } from "./transport";
import type { ControlComponent, ControlAction } from "./types";

export type ControlResult =
   | { kind: "ok" }
   | { kind: "rejected"; status: number; message: string }   // server replied with an error
   | { kind: "unreachable"; cause: Error };                  // network / DNS / refused

export async function sendControl(
   component: ControlComponent,
   action:    ControlAction,
   signal?:   AbortSignal,
): Promise<ControlResult> {
   let context: ClientContext;
   try {
      context = loadClientContext();
   } catch (e) {
      return { kind: "unreachable", cause: new Error(formatError(e)) };
   }
   try {
      const response = await requestHttps(context.endpoints.control, {
         method:  "POST",
         headers: { "Content-Type": "application/json" },
         body:    JSON.stringify({ component, action }),
         timeoutMs: context.settings.requestTimeoutMs,
         signal,
         tls: context.tls,
      });
      if (response.status === 204) return { kind: "ok" };
      const message = response.body.trim() || `HTTP ${response.status}`;
      return { kind: "rejected", status: response.status, message: redactSecrets(message) };
   } catch (e) {
      return { kind: "unreachable", cause: new Error(formatError(e)) };
   }
}
