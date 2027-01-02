import assert from "node:assert/strict";
import { test } from "node:test";

import {
   FrameAssembler,
   HeartbeatMonitor,
   computeAcceptKey,
   connectWebSocket,
   decodeServerFrame,
   encodeClientFrame,
   requestHttps,
   type DecodedFrame,
} from "./transport.ts";
import type { TlsOptions } from "./config.ts";

const TLS: TlsOptions = {
   cert: "-----BEGIN CERTIFICATE-----\ncert\n-----END CERTIFICATE-----\n",
   key: "-----BEGIN EC PRIVATE KEY-----\nkey\n-----END EC PRIVATE KEY-----\n",
   ca: "-----BEGIN CERTIFICATE-----\nca\n-----END CERTIFICATE-----\n",
   rejectUnauthorized: true,
};

const CALLBACKS = {
   onOpen() {},
   onMessage() {},
   onClose() {},
   onError() {},
};

function serverFrame(opcode: number, payload: Buffer, fin = true): Buffer {
   const first = (fin ? 0x80 : 0) | opcode;
   if (payload.length < 126) {
      return Buffer.concat([Buffer.from([first, payload.length]), payload]);
   }
   if (payload.length <= 0xffff) {
      const header = Buffer.alloc(4);
      header[0] = first;
      header[1] = 126;
      header.writeUInt16BE(payload.length, 2);
      return Buffer.concat([header, payload]);
   }
   const header = Buffer.alloc(10);
   header[0] = first;
   header[1] = 127;
   header.writeBigUInt64BE(BigInt(payload.length), 2);
   return Buffer.concat([header, payload]);
}

function unmaskClientFrame(frame: Buffer): Buffer {
   const length = frame[1] & 0x7f;
   let offset = 2;
   let payloadLength = length;
   if (length === 126) {
      payloadLength = frame.readUInt16BE(2);
      offset = 4;
   } else if (length === 127) {
      payloadLength = Number(frame.readBigUInt64BE(2));
      offset = 10;
   }
   assert.equal(frame[1] & 0x80, 0x80);
   const mask = frame.subarray(offset, offset + 4);
   const masked = frame.subarray(offset + 4, offset + 4 + payloadLength);
   const payload = Buffer.alloc(payloadLength);
   for (let i = 0; i < payloadLength; i++) payload[i] = masked[i] ^ mask[i % 4];
   return payload;
}

function decodedFrame(opcode: number, payload: Buffer, fin = true): DecodedFrame {
   return { fin, opcode, payload };
}

test("computeAcceptKey matches the RFC 6455 example", () => {
   assert.equal(computeAcceptKey("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
});

test("encodeClientFrame sets FIN, masks the payload, and round-trips", () => {
   const payload = Buffer.from("ping");
   const frame = encodeClientFrame(0x1, payload);
   assert.equal(frame[0], 0x81);
   assert.equal(frame[1] & 0x80, 0x80);
   assert.equal(frame[1] & 0x7f, payload.length);
   assert.notEqual(frame.subarray(6).toString(), payload.toString());
   assert.deepEqual(unmaskClientFrame(frame), payload);
});

test("encodeClientFrame selects 16-bit and 64-bit length encodings", () => {
   const medium = Buffer.alloc(200, 0x61);
   const mediumFrame = encodeClientFrame(0x1, medium);
   assert.equal(mediumFrame[1] & 0x7f, 126);
   assert.equal(mediumFrame.readUInt16BE(2), 200);
   assert.deepEqual(unmaskClientFrame(mediumFrame), medium);

   const large = Buffer.alloc(70_000, 0x62);
   const largeFrame = encodeClientFrame(0x2, large);
   assert.equal(largeFrame[1] & 0x7f, 127);
   assert.equal(Number(largeFrame.readBigUInt64BE(2)), 70_000);
   assert.deepEqual(unmaskClientFrame(largeFrame), large);
});

test("decodeServerFrame parses small frames and returns trailing bytes", () => {
   const payload = Buffer.from('{"ok":true}');
   const trailing = Buffer.from([0xde, 0xad]);
   const decoded = decodeServerFrame(Buffer.concat([serverFrame(0x1, payload), trailing]));
   assert.ok(decoded);
   assert.equal(decoded.frame.fin, true);
   assert.equal(decoded.frame.opcode, 0x1);
   assert.deepEqual(decoded.frame.payload, payload);
   assert.deepEqual(decoded.rest, trailing);
});

test("decodeServerFrame returns null until a full frame is available", () => {
   const frame = serverFrame(0x1, Buffer.from("partial"));
   assert.equal(decodeServerFrame(frame.subarray(0, frame.length - 1)), null);
   assert.equal(decodeServerFrame(frame.subarray(0, 1)), null);
});

test("decodeServerFrame parses 16-bit and 64-bit payload lengths", () => {
   const medium = Buffer.alloc(300, 0x7a);
   const mediumDecoded = decodeServerFrame(serverFrame(0x1, medium));
   assert.ok(mediumDecoded);
   assert.equal(mediumDecoded.frame.payload.length, 300);

   const large = Buffer.alloc(66_000, 0x7b);
   const largeDecoded = decodeServerFrame(serverFrame(0x2, large));
   assert.ok(largeDecoded);
   assert.equal(largeDecoded.frame.payload.length, 66_000);
});

test("decodeServerFrame rejects masked, oversized, and invalid control frames", () => {
   const masked = Buffer.from([0x81, 0x80 | 2, 0x00, 0x00, 0x00, 0x00, 0x61, 0x62]);
   assert.throws(() => decodeServerFrame(masked), /must not be masked/);

   const oversized = Buffer.alloc(10);
   oversized[0] = 0x81;
   oversized[1] = 127;
   oversized.writeBigUInt64BE(BigInt(8 * 1024 * 1024 + 1), 2);
   assert.throws(() => decodeServerFrame(oversized), /exceeds size limit/);

   const badControl = Buffer.concat([Buffer.from([0x88, 126, 0x00, 0x80]), Buffer.alloc(128)]);
   assert.throws(() => decodeServerFrame(badControl), /invalid websocket control frame/);
});

test("FrameAssembler emits text messages and ignores pongs", () => {
   const assembler = new FrameAssembler();
   assert.deepEqual(assembler.feed(decodedFrame(0x1, Buffer.from("hello"))), [{ kind: "text", text: "hello" }]);
   assert.deepEqual(assembler.feed(decodedFrame(0xa, Buffer.alloc(0))), []);
});

test("FrameAssembler reassembles fragmented text messages", () => {
   const assembler = new FrameAssembler();
   assert.deepEqual(assembler.feed(decodedFrame(0x1, Buffer.from("hel"), false)), []);
   assert.deepEqual(assembler.feed(decodedFrame(0x0, Buffer.from("lo"), true)), [{ kind: "text", text: "hello" }]);
});

test("FrameAssembler reports binary frames without text conversion", () => {
   const assembler = new FrameAssembler();
   assert.deepEqual(assembler.feed(decodedFrame(0x2, Buffer.from([0x00, 0xff]))), [{ kind: "binary" }]);
});

test("FrameAssembler returns ping payloads and close codes", () => {
   const assembler = new FrameAssembler();
   const ping = assembler.feed(decodedFrame(0x9, Buffer.from("pong-me")));
   assert.equal(ping.length, 1);
   assert.equal(ping[0].kind, "ping");
   assert.deepEqual((ping[0] as { payload: Buffer }).payload, Buffer.from("pong-me"));

   const closePayload = Buffer.alloc(2 + 4);
   closePayload.writeUInt16BE(1001, 0);
   closePayload.write("gone", 2);
   assert.deepEqual(assembler.feed(decodedFrame(0x8, closePayload)), [
      { kind: "close", code: 1001, reason: "gone" },
   ]);
   assert.deepEqual(assembler.feed(decodedFrame(0x8, Buffer.alloc(0))), [
      { kind: "close", code: 1005, reason: "" },
   ]);
});

test("FrameAssembler rejects unexpected continuations and interleaved data", () => {
   const assembler = new FrameAssembler();
   assert.deepEqual(assembler.feed(decodedFrame(0x0, Buffer.from("x"))), [
      { kind: "error", message: "unexpected websocket continuation frame" },
   ]);
   assert.deepEqual(assembler.feed(decodedFrame(0x1, Buffer.from("a"), false)), []);
   assert.deepEqual(assembler.feed(decodedFrame(0x1, Buffer.from("b"))), [
      { kind: "error", message: "unexpected websocket data frame during fragmented message" },
   ]);
});

test("requestHttps rejects plaintext and invalid controller URLs", async () => {
   await assert.rejects(
      requestHttps("http://localhost:4000/status", { tls: TLS }),
      /https required/,
   );
   await assert.rejects(
      requestHttps("http://controller.example.test:4000/control", { tls: TLS }),
      /https required/,
   );
   await assert.rejects(requestHttps("not a url", { tls: TLS }), /invalid controller URL/);
});

test("HeartbeatMonitor pings after silence and times out without activity", () => {
   const monitor = new HeartbeatMonitor(10_000, 10_000, 0);
   assert.equal(monitor.poll(9_999), "none");
   assert.equal(monitor.poll(10_000), "ping");
   assert.equal(monitor.poll(19_999), "none");
   assert.equal(monitor.poll(20_000), "timeout");
});

test("HeartbeatMonitor resets the ping deadline on activity", () => {
   const monitor = new HeartbeatMonitor(10_000, 10_000, 0);
   assert.equal(monitor.poll(10_000), "ping");
   monitor.noteActivity(15_000);
   assert.equal(monitor.poll(24_999), "none");
   assert.equal(monitor.poll(25_000), "ping");
});

test("connectWebSocket rejects plaintext and invalid websocket URLs", () => {
   assert.throws(
      () => connectWebSocket("ws://controller.example.test:4000/subscribe", TLS, CALLBACKS),
      /wss required/,
   );
   assert.throws(
      () => connectWebSocket("https://controller.example.test:4000/subscribe", TLS, CALLBACKS),
      /wss required/,
   );
   assert.throws(() => connectWebSocket("not a url", TLS, CALLBACKS), /invalid websocket URL/);
});
