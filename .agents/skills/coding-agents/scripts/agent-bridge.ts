// Bridge between an agent session (Claude Code or a script) and another coding agent that runs as a
// long-lived JSON-RPC server: Codex (`codex app-server`) or an ACP agent (`agy acp`, `gemini --acp`).
//
// `start` runs in the background and owns the agent process. The other commands talk to it through
// files in the session folder:
//   inbox.ndjson  commands for the bridge (written by send / approve / deny / interrupt / stop)
//   events.log    one line per event, for a monitor (`tail -n +1 -f events.log`)
//   turn-<n>.md   the agent's full answer for turn n
//   state.json    pid, agent, session id, turn, busy
//   protocol.log  raw JSON-RPC traffic, with --debug
//
// Usage: node agent-bridge.ts <start|send|approve|deny|interrupt|stop|status> --dir <folder> [...]
// See ../references/bridge.md.

import { type ChildProcess, spawn, spawnSync } from "node:child_process";
import {
	appendFileSync,
	existsSync,
	mkdirSync,
	openSync,
	readFileSync,
	readSync,
	statSync,
	writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";

type Json = Record<string, unknown>;
type AgentName = "codex" | "agy" | "gemini";
type Sandbox = "read-only" | "workspace-write";
type AutoPolicy = "ask" | "decline" | "accept";

interface StartOptions {
	agent: AgentName;
	dir: string;
	cwd: string;
	sandbox: Sandbox;
	auto: AutoPolicy;
	model?: string;
	effort?: string;
	resume?: string;
	debug: boolean;
}

interface Rpc {
	request(method: string, params: unknown): Promise<Json>;
	notify(method: string, params: unknown): void;
}

interface Adapter {
	argv: string[];
	start(rpc: Rpc): Promise<string>;
	prompt(text: string): void;
	interrupt(): void;
	onNotification(method: string, params: Json): void;
	onRequest(method: string, params: Json): Promise<unknown>;
}

interface Context {
	emit(type: string, detail?: string): void;
	askApproval(summary: string): Promise<boolean>;
	turnStarted(): void;
	turnDone(status: string, text: string, error?: string): void;
	readonly opts: StartOptions;
}

const USAGE = `Usage:
  node agent-bridge.ts start --agent codex|agy|gemini --dir <folder> [--cwd <folder>]
      [--sandbox read-only|workspace-write] [--auto ask|decline|accept]
      [--model <id>] [--effort <level>] [--resume <session id>] [--debug]
  node agent-bridge.ts send --dir <folder> (--file <brief.md> | <text...>)
  node agent-bridge.ts approve|deny --dir <folder> <approval number>
  node agent-bridge.ts interrupt|stop|status --dir <folder>`;

const paths = (dir: string) => ({
	inbox: join(dir, "inbox.ndjson"),
	events: join(dir, "events.log"),
	state: join(dir, "state.json"),
	protocol: join(dir, "protocol.log"),
	turn: (n: number) => join(dir, `turn-${n}.md`),
});

const str = (v: unknown): string =>
	typeof v === "string" ? v : v === undefined || v === null ? "" : JSON.stringify(v);
const oneLine = (s: string, max = 200): string => {
	const flat = s.replace(/\s+/g, " ").trim();
	return flat.length > max ? `${flat.slice(0, max)}...` : flat;
};
const obj = (v: unknown): Json => (v && typeof v === "object" ? (v as Json) : {});

function fail(message: string): never {
	console.error(message);
	process.exit(1);
}

function isAlive(pid: number): boolean {
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

function readState(dir: string): Json | undefined {
	const file = paths(dir).state;
	return existsSync(file) ? obj(JSON.parse(readFileSync(file, "utf8"))) : undefined;
}

// --- Codex: app-server protocol (experimental; regenerate its schema with
// `codex app-server generate-json-schema --out <dir>` when a method stops working) ---

function codexAdapter(ctx: Context): Adapter {
	const { opts } = ctx;
	let rpc: Rpc;
	let threadId = "";
	let turnId = "";
	let text = "";

	const startTurn = (input: string) => {
		const params: Json = { threadId, input: [{ type: "text", text: input }] };
		if (opts.effort) params.effort = opts.effort;
		ctx.turnStarted();
		rpc.request("turn/start", params).then(
			(r) => {
				turnId = str(obj(r.turn).id);
			},
			(e: Error) => ctx.turnDone("failed", "", e.message),
		);
	};

	return {
		argv: ["codex", "app-server"],
		async start(r) {
			rpc = r;
			await rpc.request("initialize", { clientInfo: { name: "agent-bridge", version: "1.0.0" } });
			rpc.notify("initialized", {});
			const common: Json = { cwd: opts.cwd, sandbox: opts.sandbox, approvalPolicy: "on-request" };
			if (opts.model) common.model = opts.model;
			const res = opts.resume
				? await rpc.request("thread/resume", { ...common, threadId: opts.resume })
				: await rpc.request("thread/start", common);
			threadId = str(obj(res.thread).id);
			return threadId;
		},
		prompt(input) {
			if (!turnId) {
				startTurn(input);
				return;
			}
			// A turn is running: add the message to it.
			rpc.request("turn/steer", { threadId, expectedTurnId: turnId, input: [{ type: "text", text: input }] }).then(
				() => ctx.emit("steered", oneLine(input, 80)),
				() => startTurn(input), // the turn ended in the meantime
			);
		},
		interrupt() {
			if (turnId) rpc.request("turn/interrupt", { threadId, turnId }).catch(() => {});
		},
		onNotification(method, params) {
			const item = obj(params.item);
			if (method === "item/started") {
				if (item.type === "commandExecution") ctx.emit("tool", `command: ${oneLine(str(item.command))}`);
				else if (item.type === "fileChange")
					ctx.emit("tool", `edit: ${(item.changes as Json[] | undefined)?.map((c) => str(c.path)).join(", ")}`);
				else if (item.type === "mcpToolCall") ctx.emit("tool", `mcp: ${str(item.server)}.${str(item.tool)}`);
				else if (item.type === "webSearch") ctx.emit("tool", `web search: ${oneLine(str(item.query), 80)}`);
			} else if (method === "item/completed") {
				if (item.type === "agentMessage") text += `${str(item.text)}\n\n`;
				else if (item.type === "imageGeneration" && item.savedPath) ctx.emit("image", str(item.savedPath));
			} else if (method === "turn/completed") {
				const turn = obj(params.turn);
				turnId = "";
				ctx.turnDone(str(turn.status), text.trim(), str(obj(turn.error).message) || undefined);
				text = "";
			} else if (method === "error") {
				ctx.emit("error", `${oneLine(str(obj(params.error).message))}${params.willRetry ? " (retrying)" : ""}`);
			}
		},
		async onRequest(method, params) {
			if (method === "item/commandExecution/requestApproval") {
				const ok = await ctx.askApproval(
					`command: ${oneLine(str(params.command))}${params.reason ? ` (${oneLine(str(params.reason), 100)})` : ""}`,
				);
				return { decision: ok ? "accept" : "decline" };
			}
			if (method === "item/fileChange/requestApproval") {
				const ok = await ctx.askApproval(
					`file edit${params.grantRoot ? ` under ${str(params.grantRoot)}` : ""}${params.reason ? ` (${oneLine(str(params.reason), 100)})` : ""}`,
				);
				return { decision: ok ? "accept" : "decline" };
			}
			if (method === "item/permissions/requestApproval") {
				const ok = await ctx.askApproval(`permissions: ${oneLine(str(params.permissions), 150)}`);
				return ok ? { permissions: params.permissions, scope: "turn" } : { permissions: {} };
			}
			throw new Error(`agent-bridge does not handle ${method}`);
		},
	};
}

// --- ACP agents: Antigravity CLI and Gemini CLI ---

function acpAdapter(ctx: Context): Adapter {
	const { opts } = ctx;
	let rpc: Rpc;
	let sessionId = "";
	let busy = false;
	let text = "";
	const queue: string[] = [];

	const argv =
		opts.agent === "agy"
			? ["agy", "acp", "--sandbox"]
			: ["gemini", "--acp", "--approval-mode", opts.sandbox === "read-only" ? "plan" : "default"];
	if (opts.agent === "gemini" && opts.model) argv.push("-m", opts.model);

	const run = (input: string) => {
		busy = true;
		text = "";
		ctx.turnStarted();
		rpc.request("session/prompt", { sessionId, prompt: [{ type: "text", text: input }] }).then(
			(r) => finish(str(r.stopReason) || "end_turn"),
			(e: Error) => finish("failed", e.message),
		);
	};
	const finish = (status: string, error?: string) => {
		busy = false;
		ctx.turnDone(status, text.trim(), error);
		const next = queue.shift();
		if (next !== undefined) run(next);
	};

	return {
		argv,
		async start(r) {
			rpc = r;
			await rpc.request("initialize", {
				protocolVersion: 1,
				clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
			});
			if (opts.resume) {
				await rpc.request("session/load", { sessionId: opts.resume, cwd: opts.cwd, mcpServers: [] });
				sessionId = opts.resume;
			} else {
				sessionId = str((await rpc.request("session/new", { cwd: opts.cwd, mcpServers: [] })).sessionId);
			}
			if (opts.agent === "agy" && opts.sandbox === "read-only") {
				// agy's ACP server starts in its "default" mode, which edits workspace files without a
				// permission request, so the bridge can't refuse them. "plan" is its read-only mode.
				// Fail rather than run a read-only session that can write.
				await rpc.request("session/set_mode", { sessionId, modeId: "plan" }).catch((e: Error) => {
					throw new Error(`could not put agy in plan mode: ${e.message}`);
				});
			}
			if (opts.model && opts.agent === "agy") {
				await rpc
					.request("session/set_model", { sessionId, modelId: opts.model })
					.catch((e: Error) => ctx.emit("warning", `model not set: ${e.message}`));
			}
			return sessionId;
		},
		prompt(input) {
			if (!busy) {
				run(input);
				return;
			}
			// ACP has no way to add to a running turn: run it after this one.
			queue.push(input);
			ctx.emit("queued", `runs after the current turn (${queue.length} waiting)`);
		},
		interrupt() {
			if (busy) rpc.notify("session/cancel", { sessionId });
		},
		onNotification(method, params) {
			if (method !== "session/update") return;
			const update = obj(params.update);
			const kind = str(update.sessionUpdate);
			if (kind === "agent_message_chunk") {
				const content = obj(update.content);
				if (content.type === "text") text += str(content.text);
			} else if (kind === "tool_call") {
				ctx.emit("tool", `${str(update.kind) || "tool"}: ${oneLine(str(update.title), 150)}`);
			}
		},
		async onRequest(method, params) {
			if (method !== "session/request_permission") throw new Error(`agent-bridge does not handle ${method}`);
			const tool = obj(params.toolCall);
			const options = (params.options as Json[] | undefined) ?? [];
			const kind = str(tool.kind);
			const summary = `${kind || "tool"}: ${oneLine(str(tool.title), 150)}`;
			let ok = false;
			if (opts.sandbox === "read-only" && ["edit", "delete", "move"].includes(kind)) {
				ctx.emit("denied", `${summary} (read-only session)`);
			} else {
				ok = await ctx.askApproval(summary);
			}
			const pick = options.find((o) => o.kind === (ok ? "allow_once" : "reject_once"));
			return pick
				? { outcome: { outcome: "selected", optionId: pick.optionId } }
				: { outcome: { outcome: "cancelled" } };
		},
	};
}

// --- start: the long-running bridge process ---

function quoteForCmd(arg: string): string {
	if (/["%^&|<>]/.test(arg)) fail(`agent-bridge: unsupported character in argument: ${arg}`);
	return /\s/.test(arg) ? `"${arg}"` : arg;
}

function killTree(child: ChildProcess) {
	if (child.pid === undefined || child.exitCode !== null) return;
	if (process.platform === "win32") spawnSync("taskkill", ["/pid", String(child.pid), "/T", "/F"], { stdio: "ignore" });
	else child.kill();
}

async function startBridge(opts: StartOptions) {
	const p = paths(opts.dir);
	mkdirSync(opts.dir, { recursive: true });
	const old = readState(opts.dir);
	if (old && typeof old.pid === "number" && isAlive(old.pid) && old.pid !== process.pid) {
		fail(`agent-bridge: a bridge (pid ${old.pid}) is already running in ${opts.dir}`);
	}

	let turn = Number(old?.turn ?? 0);
	let busy = false;
	let sessionId = "";
	let approvalCount = 0;
	const approvals = new Map<number, (ok: boolean) => void>();

	const saveState = () =>
		writeFileSync(
			p.state,
			JSON.stringify(
				{ pid: process.pid, agent: opts.agent, cwd: opts.cwd, sandbox: opts.sandbox, sessionId, turn, busy },
				null,
				2,
			),
		);
	const emit = (type: string, detail = "") => {
		const time = new Date().toTimeString().slice(0, 8);
		appendFileSync(p.events, `${time} ${type}${detail ? ` ${detail}` : ""}\n`);
	};

	const ctx: Context = {
		opts,
		emit,
		askApproval(summary) {
			const n = ++approvalCount;
			if (opts.auto !== "ask") {
				const ok = opts.auto === "accept";
				emit(ok ? "approved" : "denied", `#${n} ${summary} (auto)`);
				return Promise.resolve(ok);
			}
			emit("approval", `#${n} ${summary} -> approve|deny ${n}`);
			return new Promise((res) => approvals.set(n, res));
		},
		turnStarted() {
			turn++;
			busy = true;
			saveState();
			emit("turn-started", String(turn));
		},
		turnDone(status, text, error) {
			busy = false;
			writeFileSync(p.turn(turn), `${text}\n`);
			saveState();
			emit(
				"turn-done",
				`${turn} ${status}${error ? ` error: ${oneLine(error)}` : ""} -> ${p.turn(turn)} | ${oneLine(text, 160)}`,
			);
		},
	};

	const adapter = opts.agent === "codex" ? codexAdapter(ctx) : acpAdapter(ctx);
	const shell = process.platform === "win32";
	const child = shell
		? spawn(adapter.argv.map(quoteForCmd).join(" "), { cwd: opts.cwd, shell: true, stdio: ["pipe", "pipe", "pipe"] })
		: spawn(adapter.argv[0], adapter.argv.slice(1), { cwd: opts.cwd, stdio: ["pipe", "pipe", "pipe"] });

	const log = (dir: string, line: string) => {
		if (opts.debug) appendFileSync(p.protocol, `${dir} ${line}\n`);
	};
	const write = (msg: Json) => {
		const line = JSON.stringify({ jsonrpc: "2.0", ...msg });
		log(">>", line);
		child.stdin?.write(`${line}\n`);
	};

	let nextId = 1;
	const pending = new Map<number, { resolve: (r: Json) => void; reject: (e: Error) => void }>();
	const rpc: Rpc = {
		request(method, params) {
			const id = nextId++;
			write({ id, method, params });
			return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
		},
		notify(method, params) {
			write({ method, params });
		},
	};

	let buf = "";
	child.stdout?.on("data", (data: Buffer) => {
		buf += data.toString("utf8");
		for (let i = buf.indexOf("\n"); i >= 0; i = buf.indexOf("\n")) {
			const line = buf.slice(0, i).trim();
			buf = buf.slice(i + 1);
			if (!line) continue;
			log("<<", line);
			let msg: Json;
			try {
				msg = obj(JSON.parse(line));
			} catch {
				continue;
			}
			const method = typeof msg.method === "string" ? msg.method : undefined;
			if (msg.id !== undefined && !method) {
				const waiter = pending.get(Number(msg.id));
				pending.delete(Number(msg.id));
				if (msg.error) waiter?.reject(new Error(str(obj(msg.error).message) || "request failed"));
				else waiter?.resolve(obj(msg.result));
			} else if (msg.id !== undefined && method) {
				adapter.onRequest(method, obj(msg.params)).then(
					(result) => write({ id: msg.id, result }),
					(e: Error) => write({ id: msg.id, error: { code: -32601, message: e.message } }),
				);
			} else if (method) {
				adapter.onNotification(method, obj(msg.params));
			}
		}
	});
	let stderrTail = "";
	child.stderr?.on("data", (data: Buffer) => {
		stderrTail = (stderrTail + data.toString("utf8")).slice(-2000);
		log("!!", data.toString("utf8").trimEnd());
	});

	let stopping = false;
	const shutdown = (reason: string, code = 0) => {
		if (stopping) return;
		stopping = true;
		for (const res of approvals.values()) res(false);
		killTree(child);
		busy = false;
		saveState();
		emit("stopped", reason);
		process.exit(code);
	};
	child.on("exit", (code) => {
		if (!stopping) shutdown(`agent exited (code ${code})${stderrTail ? `: ${oneLine(stderrTail)}` : ""}`, 1);
	});
	child.on("error", (e) => shutdown(`could not start ${adapter.argv[0]}: ${e.message}`, 1));
	process.on("SIGINT", () => shutdown("interrupted"));
	process.on("SIGTERM", () => shutdown("terminated"));

	// Ignore commands written before this start.
	let offset = existsSync(p.inbox) ? statSync(p.inbox).size : 0;
	saveState();
	emit("starting", `${opts.agent} in ${opts.cwd} (${opts.sandbox}, approvals: ${opts.auto})`);

	try {
		sessionId = await adapter.start(rpc);
	} catch (e) {
		shutdown(`start failed: ${(e as Error).message}`, 1);
		return;
	}
	saveState();
	emit("ready", `session ${sessionId}`);

	const handle = (cmd: Json) => {
		const n = Number(cmd.id);
		switch (cmd.cmd) {
			case "prompt":
				adapter.prompt(str(cmd.text));
				break;
			case "approve":
			case "deny": {
				const res = approvals.get(n);
				if (!res) {
					emit("warning", `no approval #${n} is waiting`);
					break;
				}
				approvals.delete(n);
				emit(cmd.cmd === "approve" ? "approved" : "denied", `#${n}`);
				res(cmd.cmd === "approve");
				break;
			}
			case "interrupt":
				adapter.interrupt();
				emit("interrupt", busy ? "sent" : "nothing running");
				break;
			case "stop":
				shutdown("stop requested");
				break;
			default:
				emit("warning", `unknown command ${str(cmd.cmd)}`);
		}
	};

	setInterval(() => {
		if (!existsSync(p.inbox)) return;
		const size = statSync(p.inbox).size;
		if (size <= offset) return;
		const fd = openSync(p.inbox, "r");
		const chunk = Buffer.alloc(size - offset);
		readSync(fd, chunk, 0, chunk.length, offset);
		offset = size;
		for (const line of chunk.toString("utf8").split("\n")) {
			if (!line.trim()) continue;
			try {
				handle(obj(JSON.parse(line)));
			} catch {
				emit("warning", `bad inbox line: ${oneLine(line, 80)}`);
			}
		}
	}, 250);
}

// --- client commands ---

function sendCommand(dir: string, cmd: Json) {
	const state = readState(dir);
	if (!state || typeof state.pid !== "number" || !isAlive(state.pid)) {
		fail(`agent-bridge: no bridge is running in ${dir}. Start one with: node agent-bridge.ts start ...`);
	}
	appendFileSync(paths(dir).inbox, `${JSON.stringify(cmd)}\n`);
}

const { values, positionals } = parseArgs({
	allowPositionals: true,
	options: {
		agent: { type: "string" },
		dir: { type: "string" },
		cwd: { type: "string" },
		sandbox: { type: "string", default: "read-only" },
		auto: { type: "string", default: "ask" },
		model: { type: "string" },
		effort: { type: "string" },
		resume: { type: "string" },
		file: { type: "string" },
		debug: { type: "boolean", default: false },
		help: { type: "boolean", short: "h" },
	},
});

const [command, ...rest] = positionals;
if (values.help || !command) {
	console.log(USAGE);
	process.exit(values.help ? 0 : 1);
}
if (!values.dir) fail(`agent-bridge: --dir is required\n${USAGE}`);
const dir = resolve(values.dir);

switch (command) {
	case "start": {
		const agent = values.agent;
		if (agent !== "codex" && agent !== "agy" && agent !== "gemini")
			fail("agent-bridge: --agent must be codex, agy or gemini");
		const sandbox = values.sandbox;
		if (sandbox !== "read-only" && sandbox !== "workspace-write")
			fail("agent-bridge: --sandbox must be read-only or workspace-write");
		const auto = values.auto;
		if (auto !== "ask" && auto !== "decline" && auto !== "accept")
			fail("agent-bridge: --auto must be ask, decline or accept");
		await startBridge({
			agent,
			dir,
			cwd: resolve(values.cwd ?? process.cwd()),
			sandbox,
			auto,
			model: values.model,
			effort: values.effort,
			resume: values.resume,
			debug: values.debug ?? false,
		});
		break;
	}
	case "send": {
		const text = values.file ? readFileSync(values.file, "utf8") : rest.join(" ");
		if (!text.trim()) fail("agent-bridge: nothing to send");
		sendCommand(dir, { cmd: "prompt", text });
		break;
	}
	case "approve":
	case "deny": {
		const n = Number(rest[0]);
		if (!Number.isInteger(n) || n < 1) fail(`agent-bridge: ${command} needs an approval number`);
		sendCommand(dir, { cmd: command, id: n });
		break;
	}
	case "interrupt":
	case "stop":
		sendCommand(dir, { cmd: command });
		break;
	case "status": {
		const state = readState(dir);
		if (!state) fail(`agent-bridge: no bridge state in ${dir}`);
		console.log(JSON.stringify({ ...state, running: typeof state.pid === "number" && isAlive(state.pid) }, null, 2));
		break;
	}
	default:
		fail(`agent-bridge: unknown command ${command}\n${USAGE}`);
}
