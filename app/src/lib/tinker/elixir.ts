/* Elixir highlighting: legacy-modes has no Elixir mode, so a small one on its `simpleMode`. */
import { simpleMode } from "@codemirror/legacy-modes/mode/simple-mode";

const KEYWORDS = /(?:after|alias|and|case|catch|cond|def|defdelegate|defexception|defguard|defimpl|defmacro|defmacrop|defmodule|defp|defprotocol|defstruct|do|else|end|fn|for|if|import|in|not|or|quote|raise|receive|require|rescue|try|unless|unquote|use|when|with)(?![\w?!:])/;

export const elixir = simpleMode({
  start: [
    { regex: /#.*/, token: "comment" },
    { regex: /"""/, token: "string", next: "heredoc" },
    { regex: /"(?:\\.|[^"\\])*"?/, token: "string" },
    { regex: /'(?:\\.|[^'\\])*'?/, token: "string" },
    { regex: /~[a-zA-Z](?:\([^)]*\)|\[[^\]]*\]|\{[^}]*\}|\/[^/]*\/|"[^"]*")[a-z]*/, token: "string" },
    { regex: /:(?:"(?:\\.|[^"\\])*"|[A-Za-z_]\w*[?!]?)/, token: "atom" },
    { regex: /[a-z_]\w*[?!]?:(?!:)/, token: "atom" },
    { regex: /(?:true|false|nil)(?![\w?!])/, token: "atom" },
    { regex: KEYWORDS, token: "keyword" },
    { regex: /@\w+/, token: "meta" },
    { regex: /0x[\da-fA-F_]+|0b[01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:e[+-]?\d+)?/, token: "number" },
    { regex: /[A-Z]\w*/, token: "typeName" },
    { regex: /[a-z_]\w*[?!]?/, token: "variableName" },
    { regex: /\|>|->|<-|=>|<>|\+\+|--|&&|\|\||[=!<>]=?|[+\-*/&|^]/, token: "operator" },
  ],
  heredoc: [
    { regex: /"""/, token: "string", next: "start" },
    { regex: /(?:[^"]|"(?!""))+/, token: "string" },
  ],
});
