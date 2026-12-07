/* Wire types for Paddock Tinker. See docs/tinker-protocol.md (the contract with the engine). */

export type Node_ =
  | { k: "null" }
  | { k: "bool"; v: boolean }
  | { k: "int"; v: number }
  | { k: "float"; v: number }
  | { k: "string"; v: string; len?: number; truncated?: boolean; binary?: boolean }
  | { k: "array"; len?: number; list?: boolean; items: { key: string | number; value: Node_ }[]; truncated?: boolean }
  | { k: "object"; class: string; id?: string; props: { name: string; vis?: string; value: Node_ }[]; truncated?: boolean }
  | { k: "model"; class: string; table?: string; attributes: Record<string, Node_>; relations?: Record<string, Node_>; dirty?: string[]; exists?: boolean }
  | { k: "collection"; class?: string; len?: number; items: Node_[]; truncated?: boolean }
  | { k: "closure"; file?: string; line?: number }
  | { k: "resource"; type?: string }
  | { k: "enum"; class: string; case: string; value?: string | number | null }
  | { k: "datetime"; class?: string; iso: string; human?: string }
  | { k: "html"; v: string }
  | { k: "recursion"; ref?: string }
  | { k: "depth"; class?: string };

export interface TraceFrame { file?: string; line?: number; call?: string }

/** One NDJSON event from `paddock tinker run --stream`. */
export type Ev =
  | { t: "start"; driver?: string; php?: string; sapi?: string; cwd?: string; framework_version?: string; language?: string; runtime?: string }
  | { t: "stdout"; line: number | null; text: string }
  | { t: "result"; line: number | null; value: Node_; expr?: string }
  | { t: "dump"; line: number | null; value: Node_ }
  | { t: "query"; sql: string; bindings?: unknown[]; ms: number; connection?: string; line?: number | null }
  | { t: "mail"; subject?: string; from?: string; to?: string[]; html?: string; text?: string; line?: number | null }
  | { t: "log"; level?: string; message: string; context?: unknown }
  | { t: "warning"; severity?: string; message: string; file?: string; line?: number }
  | { t: "error"; class?: string; message: string; file?: string; line?: number; trace?: TraceFrame[] }
  | { t: "end"; ms?: number; memory_peak?: number; queries?: number; ok?: boolean };

export type RunStatus = "idle" | "running" | "ok" | "error" | "cancelled";

export interface Run {
  status: RunStatus;
  events: Ev[];
  /** stderr / transport failure text when the runner itself failed */
  failure?: string;
  startedAt?: number;
  /** Source line offset when only a selection was run (event lines are relative to the selection). */
  lineOffset: number;
  /** Code that was sent, for AI "last output" context and history. */
  code: string;
}

export interface Tab {
  id: string;
  title: string;
  code: string;
  site: string;
  /** Language id; "" or absent means "detect from the site". */
  lang?: string;
  /** "" = run locally */
  conn: string;
  messages: ChatMsg[];
}

export interface ChatMsg { role: "user" | "assistant"; content: string; error?: boolean }

export interface Settings {
  editorTheme: "auto" | "midnight" | "paper" | "solar" | "mono";
  fontFamily: "mono" | "menlo" | "system";
  fontSize: number;
  layout: "vertical" | "horizontal";
  autoEval: boolean;
  autoEvalMs: number;
  traceQueries: boolean;
  maxDepth: number;
  maxItems: number;
  timeoutMs: number;
  driver: string;
  notifyNoDriver: boolean;
  /** Inline AI suggestions while typing. Off unless the user turns it on. */
  inlineAi: boolean;
  aiProvider: "anthropic" | "openai" | "mistral" | "custom";
  aiModel: string;
  aiBaseUrl: string;
}

export const DEFAULT_SETTINGS: Settings = {
  editorTheme: "auto", fontFamily: "mono", fontSize: 13, layout: "vertical", autoEval: false, autoEvalMs: 800,
  traceQueries: true, maxDepth: 6, maxItems: 200, timeoutMs: 30000, driver: "auto", notifyNoDriver: true,
  inlineAi: false, aiProvider: "anthropic", aiModel: "", aiBaseUrl: "",
};

export interface Snippet { name: string; code: string; language?: string | null; tags?: string[]; site?: string | null }
export interface HistoryEntry { id?: string | number; ts?: string | number; site?: string | null; code: string; ok?: boolean; ms?: number; source?: string; language?: string }
export interface Language { id: string; label: string; starter: string; available: boolean }
export interface Languages { detected: string; trusted: boolean; languages: Language[] }
export interface Conn { id: string; label?: string; kind: string }
export interface Completion { label: string; kind?: string; detail?: string; insert?: string }
