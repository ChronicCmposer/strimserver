import { createHash, randomBytes } from "node:crypto";
import { Agent, request as httpsRequest } from "node:https";
import type { IncomingHttpHeaders } from "node:http";
import type { Duplex } from "node:stream";
import type { TlsOptions } from "./config";

const MAX_RESPONSE_BYTES = 4 * 1024 * 1024;
const MAX_MESSAGE_BYTES = 8 * 1024 * 1024;
const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const OPCODE_CONTINUATION = 0x0;
const OPCODE_TEXT = 0x1;
const OPCODE_BINARY = 0x2;
const OPCODE_CLOSE = 0x8;
const OPCODE_PING = 0x9;
const OPCODE_PONG = 0xa;
const HEARTBEAT_POLL_INTERVAL_MS = 1_000;
const HEARTBEAT_INTERVAL_MS = 10_000;
const HEARTBEAT_TIMEOUT_MS = 10_000;

export interface HttpResponse {
   status: number;
   headers: IncomingHttpHeaders;
   body: string;
}

export interface HttpRequestInit {
   method?: string;
   headers?: Record<string, string>;
   body?: string;
   timeoutMs?: number;
   signal?: AbortSignal;
   tls: TlsOptions;
}

export function requestHttps(url: string, init: HttpRequestInit): Promise<HttpResponse> {
   let parsed: URL;
   try {
      parsed = new URL(url);
   } catch {
      return Promise.reject(new Error(`invalid controller URL: ${url}`));
   }
   if (parsed.protocol !== "https:") {
      return Promise.reject(new Error(`insecure controller URL rejected (https required): ${url}`));
   }
   return new Promise((resolve, reject) => {
      let settled = false;
      const settle = (fn: () => void) => {
         if (settled) return;
         settled = true;
         fn();
      };
      const req = httpsRequest(
         parsed,
         {
            method: init.method ?? "GET",
            headers: init.headers,
            agent: new Agent({ ...init.tls, keepAlive: false }),
            signal: init.signal,
         },
         (res) => {
            const chunks: string[] = [];
            let size = 0;
            res.setEncoding("utf8");
            res.on("data", (chunk: string) => {
               size += chunk.length;
               if (size > MAX_RESPONSE_BYTES) {
                  res.destroy(new Error("controller response exceeded size limit"));
                  return;
               }
               chunks.push(chunk);
            });
            res.on("end", () =>
               settle(() =>
                  resolve({ status: res.statusCode ?? 0, headers: res.headers, body: chunks.join("") }),
               ),
            );
            res.on("error", (error) => settle(() => reject(error)));
         },
      );
      if (init.timeoutMs !== undefined) {
         req.setTimeout(init.timeoutMs, () =>
            req.destroy(new Error(`controller request timed out after ${init.timeoutMs}ms`)),
         );
      }
      req.on("error", (error) => settle(() => reject(error)));
      if (init.body !== undefined) req.write(init.body);
      req.end();
   });
}

export interface WebSocketCallbacks {
   onOpen(): void;
   onMessage(text: string): void;
   onClose(code: number, reason: string, wasClean: boolean): void;
   onError(error: Error): void;
}

export interface WebSocketHandle {
   close(code?: number, reason?: string): void;
}

export interface DecodedFrame {
   fin: boolean;
   opcode: number;
   payload: Buffer;
}

export type HeartbeatAction = "none" | "ping" | "timeout";

export class HeartbeatMonitor {
   #intervalMs: number;
   #timeoutMs: number;
   #lastActivityMs: number;
   #pingSentAtMs: number | null = null;

   constructor(intervalMs: number, timeoutMs: number, startedAtMs: number) {
      this.#intervalMs = intervalMs;
      this.#timeoutMs = timeoutMs;
      this.#lastActivityMs = startedAtMs;
   }

   noteActivity(nowMs: number): void {
      this.#lastActivityMs = nowMs;
      this.#pingSentAtMs = null;
   }

   poll(nowMs: number): HeartbeatAction {
      if (this.#pingSentAtMs !== null) {
         return nowMs - this.#pingSentAtMs >= this.#timeoutMs ? "timeout" : "none";
      }
      if (nowMs - this.#lastActivityMs >= this.#intervalMs) {
         this.#pingSentAtMs = nowMs;
         return "ping";
      }
      return "none";
   }
}

export function computeAcceptKey(key: string): string {
   return createHash("sha1").update(key + WS_GUID).digest("base64");
}

export function decodeServerFrame(buffer: Buffer): { frame: DecodedFrame; rest: Buffer } | null {
   if (buffer.length < 2) return null;
   const first = buffer[0];
   const second = buffer[1];
   const fin = (first & 0x80) !== 0;
   const opcode = first & 0x0f;
   if ((second & 0x80) !== 0) throw new Error("server frame must not be masked");
   let length = second & 0x7f;
   let offset = 2;
   if (length === 126) {
      if (buffer.length < offset + 2) return null;
      length = buffer.readUInt16BE(offset);
      offset += 2;
   } else if (length === 127) {
      if (buffer.length < offset + 8) return null;
      const big = buffer.readBigUInt64BE(offset);
      if (big > BigInt(MAX_MESSAGE_BYTES)) throw new Error("server frame exceeds size limit");
      length = Number(big);
      offset += 8;
   }
   if (length > MAX_MESSAGE_BYTES) throw new Error("server frame exceeds size limit");
   if (opcode >= OPCODE_CLOSE && (!fin || length > 125)) {
      throw new Error("invalid websocket control frame");
   }
   if (buffer.length < offset + length) return null;
   return {
      frame: { fin, opcode, payload: buffer.subarray(offset, offset + length) },
      rest: buffer.subarray(offset + length),
   };
}

export function encodeClientFrame(opcode: number, payload: Buffer): Buffer {
   const length = payload.length;
   const headerLength = length < 126 ? 2 : length <= 0xffff ? 4 : 10;
   const frame = Buffer.alloc(headerLength + 4 + length);
   frame[0] = 0x80 | (opcode & 0x0f);
   if (length < 126) {
      frame[1] = 0x80 | length;
   } else if (length <= 0xffff) {
      frame[1] = 0x80 | 126;
      frame.writeUInt16BE(length, 2);
   } else {
      frame[1] = 0x80 | 127;
      frame.writeBigUInt64BE(BigInt(length), 2);
   }
   const mask = randomBytes(4);
   mask.copy(frame, headerLength);
   for (let i = 0; i < length; i++) {
      frame[headerLength + 4 + i] = payload[i] ^ mask[i % 4];
   }
   return frame;
}

export type FrameEvent =
   | { kind: "text"; text: string }
   | { kind: "binary" }
   | { kind: "ping"; payload: Buffer }
   | { kind: "close"; code: number; reason: string }
   | { kind: "error"; message: string };

export class FrameAssembler {
   #fragments: Buffer[] = [];
   #fragmentOpcode: number | null = null;
   #fragmentBytes = 0;

   feed(frame: DecodedFrame): FrameEvent[] {
      switch (frame.opcode) {
         case OPCODE_TEXT:
         case OPCODE_BINARY:
            if (this.#fragmentOpcode !== null) {
               return [{ kind: "error", message: "unexpected websocket data frame during fragmented message" }];
            }
            if (frame.fin) return [this.#deliver(frame.opcode, frame.payload)];
            this.#fragmentOpcode = frame.opcode;
            this.#fragments = [frame.payload];
            this.#fragmentBytes = frame.payload.length;
            return [];
         case OPCODE_CONTINUATION: {
            if (this.#fragmentOpcode === null) {
               return [{ kind: "error", message: "unexpected websocket continuation frame" }];
            }
            this.#fragments.push(frame.payload);
            this.#fragmentBytes += frame.payload.length;
            if (this.#fragmentBytes > MAX_MESSAGE_BYTES) {
               return [{ kind: "error", message: "websocket message exceeds size limit" }];
            }
            if (!frame.fin) return [];
            const opcode = this.#fragmentOpcode;
            const payload = Buffer.concat(this.#fragments);
            this.#fragmentOpcode = null;
            this.#fragments = [];
            this.#fragmentBytes = 0;
            return [this.#deliver(opcode, payload)];
         }
         case OPCODE_PING:
            return [{ kind: "ping", payload: frame.payload }];
         case OPCODE_PONG:
            return [];
         case OPCODE_CLOSE: {
            let code = 1005;
            let reason = "";
            if (frame.payload.length >= 2) {
               code = frame.payload.readUInt16BE(0);
               reason = frame.payload.subarray(2).toString("utf8");
            }
            return [{ kind: "close", code, reason }];
         }
         default:
            return [{ kind: "error", message: `unsupported websocket opcode ${frame.opcode}` }];
      }
   }

   #deliver(opcode: number, payload: Buffer): FrameEvent {
      if (opcode === OPCODE_TEXT) return { kind: "text", text: payload.toString("utf8") };
      return { kind: "binary" };
   }
}

export function connectWebSocket(url: string, tls: TlsOptions, callbacks: WebSocketCallbacks): WebSocketHandle {
   let parsed: URL;
   try {
      parsed = new URL(url);
   } catch {
      throw new Error(`invalid websocket URL: ${url}`);
   }
   if (parsed.protocol !== "wss:") {
      throw new Error(`insecure websocket URL rejected (wss required): ${url}`);
   }

   const key = randomBytes(16).toString("base64");
   const expectedAccept = computeAcceptKey(key);
   const assembler = new FrameAssembler();
   let socket: Duplex | null = null;
   let buffer: Buffer = Buffer.alloc(0);
   let closeSent = false;
   let finished = false;
   let heartbeatTimer: ReturnType<typeof setInterval> | null = null;
   let heartbeat: HeartbeatMonitor | null = null;

   const clearHeartbeat = () => {
      if (heartbeatTimer !== null) {
         clearInterval(heartbeatTimer);
         heartbeatTimer = null;
      }
      heartbeat = null;
   };

   const noteActivity = () => {
      heartbeat?.noteActivity(Date.now());
   };

   const sendFrame = (opcode: number, payload: Buffer) => {
      if (socket === null || socket.destroyed) return;
      socket.write(encodeClientFrame(opcode, payload));
   };

   const finish = (code: number, reason: string, wasClean: boolean, sendClose: boolean) => {
      if (finished) return;
      finished = true;
      clearHeartbeat();
      if (sendClose && !closeSent) {
         closeSent = true;
         const payload = Buffer.alloc(2 + Buffer.byteLength(reason));
         payload.writeUInt16BE(code, 0);
         payload.write(reason, 2);
         sendFrame(OPCODE_CLOSE, payload);
      }
      if (socket !== null) {
         socket.end();
         socket.destroy();
         socket = null;
      }
      req.destroy();
      callbacks.onClose(code, reason, wasClean);
   };

   const fail = (error: Error) => {
      if (finished) return;
      callbacks.onError(error);
      finish(1006, "connection failed", false, false);
   };

   const startHeartbeat = () => {
      heartbeat = new HeartbeatMonitor(HEARTBEAT_INTERVAL_MS, HEARTBEAT_TIMEOUT_MS, Date.now());
      heartbeatTimer = setInterval(() => {
         const action = heartbeat?.poll(Date.now());
         if (action === "ping") {
            sendFrame(OPCODE_PING, Buffer.from("strimserver"));
         } else if (action === "timeout") {
            fail(new Error("websocket heartbeat timeout"));
         }
      }, HEARTBEAT_POLL_INTERVAL_MS);
   };

   const consume = (chunk: Buffer) => {
      if (finished) return;
      buffer = buffer.length === 0 ? chunk : Buffer.concat([buffer, chunk]);
      try {
         for (;;) {
            const decoded = decodeServerFrame(buffer);
            if (decoded === null) return;
            noteActivity();
            buffer = decoded.rest;
            for (const event of assembler.feed(decoded.frame)) {
               switch (event.kind) {
                  case "text":
                     callbacks.onMessage(event.text);
                     break;
                  case "binary":
                     break;
                  case "ping":
                     sendFrame(OPCODE_PONG, event.payload);
                     break;
                  case "close":
                     finish(event.code, event.reason, true, true);
                     break;
                  case "error":
                     fail(new Error(`websocket protocol error: ${event.message}`));
                     break;
               }
               if (finished) return;
            }
         }
      } catch (error) {
         fail(error as Error);
      }
   };

   const requestUrl = new URL(parsed.href);
   requestUrl.protocol = "https:";
   const req = httpsRequest(requestUrl, {
      method: "GET",
      agent: new Agent({ ...tls, keepAlive: false }),
      headers: {
         Connection: "Upgrade",
         Upgrade: "websocket",
         "Sec-WebSocket-Version": "13",
         "Sec-WebSocket-Key": key,
      },
   });

   req.on("upgrade", (res, upgraded: Duplex, head: Buffer) => {
      const accept = res.headers["sec-websocket-accept"];
      const upgradeHeader = res.headers.upgrade;
      if (
         res.statusCode !== 101 ||
         typeof upgradeHeader !== "string" ||
         upgradeHeader.toLowerCase() !== "websocket" ||
         accept !== expectedAccept
      ) {
         upgraded.destroy();
         fail(new Error(`websocket upgrade rejected: HTTP ${res.statusCode ?? 0}`));
         return;
      }
      socket = upgraded;
      callbacks.onOpen();
      startHeartbeat();
      if (head.length > 0) consume(head);
      upgraded.on("data", (chunk: Buffer) => consume(chunk));
      upgraded.on("end", () => finish(1006, "", false, false));
      upgraded.on("close", () => finish(1006, "", false, false));
      upgraded.on("error", (error: Error) => fail(error));
   });
   req.on("response", (res) => {
      res.resume();
      fail(new Error(`websocket upgrade rejected: HTTP ${res.statusCode ?? 0}`));
   });
   req.on("error", (error: Error) => fail(error));
   req.end();

   return {
      close(code = 1000, reason = "") {
         finish(code, reason, true, true);
      },
   };
}
