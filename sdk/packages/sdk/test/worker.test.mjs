// @author kongweiguang

//! 真实 QuickJS 工作进程验证：把真实 dist 编译产物与测试插件打成单文件源码，
//! 通过 P12 `runba-script-worker` 的长度前缀 JSON IPC 执行，覆盖全局
//! `runbaMain`/`runbaHost.call`、权限拒绝、宿主错误映射、敏感输出与无 Node/DOM。

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { bundlePluginForQuickJs } from "./helpers/bundle.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const packageRoot = join(here, "..");
const repoRoot = join(packageRoot, "..", "..", "..");

/** 定位已编译的 P12 worker 二进制；只读取工作区 target 或显式环境变量，不构建也不安装。 */
function findWorker() {
  const candidates = [
    process.env.RUNBA_SCRIPT_WORKER,
    join(repoRoot, "target", "debug", "runba-script-worker.exe"),
    join(repoRoot, "target", "release", "runba-script-worker.exe"),
    join(repoRoot, "target", "debug", "runba-script-worker"),
    join(repoRoot, "target", "release", "runba-script-worker"),
  ].filter((value) => typeof value === "string" && value.length > 0);
  return candidates.find((candidate) => existsSync(candidate));
}

const workerPath = findWorker();

class FrameChannel {
  /** 监听 stdout 并按 4 字节小端长度头拆帧，供测试宿主同步读取 worker 消息。 */
  constructor(child) {
    this.buffer = Buffer.alloc(0);
    this.queue = [];
    this.waiters = [];
    this.closed = false;
    this.stderr = "";
    child.stdout.on("data", (chunk) => {
      this.buffer = Buffer.concat([this.buffer, chunk]);
      this.parse();
    });
    child.stdout.on("end", () => this.close(new Error("worker stdout closed")));
    child.stdout.on("error", (error) => this.close(error));
    child.stderr.on("data", (chunk) => {
      this.stderr += String(chunk);
    });
    child.on("error", (error) => this.close(error));
  }

  /** 从缓冲区尽量取出完整帧并唤醒等待者；当前帧上限由测试主机自身约束。 */
  parse() {
    while (this.buffer.length >= 4) {
      const length = this.buffer.readUInt32LE(0);
      if (this.buffer.length < 4 + length) break;
      const payload = this.buffer.subarray(4, 4 + length);
      this.buffer = this.buffer.subarray(4 + length);
      let message;
      try {
        message = JSON.parse(payload.toString("utf8"));
      } catch (error) {
        this.close(error);
        return;
      }
      const waiter = this.waiters.shift();
      if (waiter) {
        clearTimeout(waiter.timer);
        waiter.resolve(message);
      } else {
        this.queue.push(message);
      }
    }
  }

  /** 标记通道关闭并拒绝所有未完成读取，防止测试挂死。 */
  close(error) {
    if (this.closed) return;
    this.closed = true;
    this.closeError = error;
    for (const waiter of this.waiters.splice(0)) {
      clearTimeout(waiter.timer);
      waiter.reject(error);
    }
  }

  /** 读取下一帧；超时会带 stderr 诊断，便于定位编译或协议不匹配。 */
  read(timeoutMs = 8000) {
    if (this.queue.length > 0) {
      return Promise.resolve(this.queue.shift());
    }
    if (this.closed) {
      return Promise.reject(this.closeError ?? new Error("worker channel closed"));
    }
    return new Promise((resolve, reject) => {
      const waiter = {
        resolve,
        reject,
        timer: setTimeout(() => {
          const index = this.waiters.indexOf(waiter);
          if (index >= 0) this.waiters.splice(index, 1);
          reject(new Error(`等待 worker 帧超时；stderr=${this.stderr}`));
        }, timeoutMs),
      };
      this.waiters.push(waiter);
    });
  }
}

/** 写入一条长度前缀 UTF-8 JSON 帧，与 P12 worker 的 IPC 格式保持一致。 */
function sendFrame(child, payload) {
  const body = Buffer.from(JSON.stringify(payload), "utf8");
  const header = Buffer.alloc(4);
  header.writeUInt32LE(body.length, 0);
  child.stdin.write(Buffer.concat([header, body]));
}

/** 生成小写 UUID v4 形状的确定性测试 callId，便于断言关联字段。 */
function callIdFor(sequence) {
  return `4c000000-0000-4000-8000-${sequence.toString(16).padStart(12, "0")}`;
}

/** 构造带固定 UUID/代次的 v1 Request，后续用例逐项修改上下文或代次。 */
function makeRequest(text, generation = 3) {
  return {
    schemaVersion: 1,
    type: "request",
    requestId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ab",
    instanceId: "018f0c1e-7a2b-7c3d-8e4f-1234567890ac",
    generation,
    pluginId: "dev.runba.worker",
    commandId: "run",
    context: { kind: "text", text },
    timeoutMs: 5000,
    locale: "zh-Hans",
  };
}

const fixtureSource = `
  import { defineCommand, base64ToBytes, bytesToBase64, textOutput } from "@runba/sdk";

  defineCommand({
    id: "run",
    accepts: ["text"],
    permissions: ["storage"],
    async run(ctx) {
      const input = ctx.text() ?? "";
      if (input === "deny") {
        await ctx.host.clipboard.readText();
        return textOutput("unreachable");
      }
      if (input === "host-error") {
        await ctx.host.storage.delete("missing");
        return textOutput("unreachable");
      }
      const globals = [
        typeof process,
        typeof Buffer,
        typeof document,
        typeof window,
        typeof fetch,
        typeof setTimeout,
      ];
      const stored = await ctx.host.storage.get("draft");
      await ctx.host.storage.set("draft", input);
      const info = await ctx.host.call("app.info");
      const roundtrip = bytesToBase64(base64ToBytes("aGVsbG8="));
      return textOutput(
        JSON.stringify({
          input,
          stored: stored ?? "",
          version: info.version,
          globals,
          roundtrip,
        }),
        { sensitive: true },
      );
    },
  });
`;

test(
  "真实 QuickJS worker 执行 dist 打包脚本并验证宿主权限/关联/敏感输出",
  { skip: workerPath === undefined ? "未找到 runba-script-worker 编译产物" : false },
  async () => {
    const { source } = bundlePluginForQuickJs(fixtureSource);
    const child = spawn(workerPath, [], {
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
      env: {},
    });
    const channel = new FrameChannel(child);
    try {
      sendFrame(child, {
        type: "load",
        protocol_version: 1,
        source,
        filename: "dist/main.js",
        memory_limit_bytes: 32 * 1024 * 1024,
        stack_limit_bytes: 512 * 1024,
        max_host_calls: 256,
      });
      const loaded = await channel.read();
      assert.deepEqual(loaded, { type: "loaded" });

      const hostCalls = [];
      const execute = async (request) => {
        sendFrame(child, { type: "execute", request });
        for (;;) {
          const message = await channel.read();
          if (message.type === "host-call") {
            hostCalls.push({ method: message.method, args: message.args });
            let result;
            let status = "ok";
            let error;
            if (message.method === "storage.get") {
              result = { value: "prior" };
            } else if (message.method === "storage.set") {
              result = {};
            } else if (message.method === "app.info") {
              result = { version: "0.1.0", platform: "windows" };
            } else if (message.method === "storage.delete") {
              status = "error";
              error = { code: "not-found", message: "missing key", retryable: false };
            } else if (message.method === "clipboard.readText") {
              result = { text: "must-not-read" };
            } else {
              result = {};
            }
            const hostCallResult =
              status === "ok"
                ? {
                    schemaVersion: 1,
                    type: "host-call-result",
                    status: "ok",
                    callId: callIdFor(message.call_seq),
                    requestId: request.requestId,
                    instanceId: request.instanceId,
                    generation: request.generation,
                    result,
                  }
                : {
                    schemaVersion: 1,
                    type: "host-call-result",
                    status: "error",
                    callId: callIdFor(message.call_seq),
                    requestId: request.requestId,
                    instanceId: request.instanceId,
                    generation: request.generation,
                    error,
                  };
            sendFrame(child, {
              type: "host-call-result",
              call_seq: message.call_seq,
              result: hostCallResult,
            });
            continue;
          }
          if (message.type === "output" || message.type === "error") {
            return message;
          }
          throw new Error(`未知 worker 消息：${JSON.stringify(message)}`);
        }
      };

      const request = makeRequest("hello");
      const success = await execute(request);
      assert.equal(success.type, "output");
      assert.equal(success.request_id, request.requestId);
      assert.equal(success.instance_id, request.instanceId);
      assert.equal(success.generation, request.generation);
      assert.equal(success.output.kind, "text");
      assert.equal(success.output.sensitive, true);
      const payload = JSON.parse(success.output.text);
      assert.equal(payload.input, "hello");
      assert.equal(payload.stored, "prior");
      assert.equal(payload.version, "0.1.0");
      assert.equal(payload.roundtrip, "aGVsbG8=");
      assert.deepEqual(payload.globals, [
        "undefined",
        "undefined",
        "undefined",
        "undefined",
        "undefined",
        "undefined",
      ]);
      assert.deepEqual(
        hostCalls.map((call) => call.method),
        ["storage.get", "storage.set", "app.info"],
      );
      assert.deepEqual(hostCalls[0].args, { key: "draft" });
      assert.deepEqual(hostCalls[1].args, { key: "draft", value: "hello" });
      assert.deepEqual(hostCalls[2].args, {});

      // 权限拒绝由 SDK 本地门在工作进程内抛出，不发送 clipboard.readText 宿主调用。
      const denied = await execute(makeRequest("deny"));
      assert.equal(denied.type, "error");
      assert.equal(denied.request_id, request.requestId);
      assert.equal(denied.instance_id, request.instanceId);
      assert.equal(denied.generation, request.generation);
      assert.equal(denied.error.code, "permission-denied");
      assert.equal(hostCalls.some((call) => call.method === "clipboard.readText"), false);

      // 宿主错误回执映射到稳定 not-found；脚本进程仍存活并继续处理下一次请求。
      const failed = await execute(makeRequest("host-error"));
      assert.equal(failed.type, "error");
      assert.equal(failed.error.code, "not-found");
      assert.equal(failed.error.message, "missing key");

      const again = await execute(makeRequest("second", 4));
      assert.equal(again.type, "output");
      assert.equal(again.generation, 4);
      assert.equal(JSON.parse(again.output.text).stored, "prior");
    } finally {
      try {
        sendFrame(child, { type: "shutdown" });
      } catch {
        // 进程可能已退出，忽略关闭写入错误。
      }
      child.stdin.end();
      child.kill();
      await new Promise((resolve) => child.once("exit", resolve));
    }
  },
);
