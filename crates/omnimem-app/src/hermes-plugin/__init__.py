"""OmniMem as Hermes Agent's memory provider.

Written by `omnimem install-hooks --hermes`, which rewrites it whole when a
newer OmniMem has a newer one: don't edit it here. Choose it with
`hermes memory setup` (or `hermes config set memory.provider omnimem`).

What it does once chosen:

* before each turn, recalls what OmniMem holds that bears on the message and
  hands it to the turn as context (`prefetch`);
* gives the agent three tools: `omnimem_recall`, `omnimem_remember` and
  `omnimem_warn_if_abandoned`;
* copies what Hermes adds to its own MEMORY.md and USER.md into OmniMem
  (`on_memory_write`);
* with `session_logs: on`, hands a finished session to OmniMem's daydream
  (`on_session_end`), which scrubs it and proposes what it learned for a
  person to accept.

It talks to OmniMem over MCP on HTTP, so OmniMem can be on this machine or
another. It needs nothing but Python's standard library, and it never stops a
turn: when OmniMem can't be reached it says nothing and Hermes carries on.
"""

from __future__ import annotations

import json
import logging
import os
import re
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Optional

from agent.memory_provider import MemoryProvider

try:  # Hermes keeps each profile's secrets apart; read the token its way.
    from agent.secret_scope import get_secret
except Exception:  # pragma: no cover - an older Hermes

    def get_secret(name: str, default: Optional[str] = None) -> Optional[str]:
        return os.environ.get(name, default)


try:
    from agent.memory_provider import spawn_context_thread
except Exception:  # pragma: no cover - an older Hermes

    def spawn_context_thread(target, *, name: str, daemon: bool = True, **_kwargs):
        return threading.Thread(target=target, name=name, daemon=daemon)


logger = logging.getLogger(__name__)

NAME = "omnimem"
CONFIG_FILE = "omnimem.json"
TOKEN_ENV = "OMNIMEM_MCP_TOKEN"
DEFAULT_URL = "http://127.0.0.1:8765/mcp"
PROTOCOL = "2025-06-18"

# A recall before a turn is on the person's time.
RECALL_SECONDS = 4.0
# A write is in the background, and loads nothing the server hasn't already.
WRITE_SECONDS = 30.0
RECALLED = 4
# The most turns OmniMem takes in one session log (MAX_REPORTED_TURNS);
# a longer session sends its last ones.
MAX_TURNS = 2000
RECALLED_CHARS = 600
# What daydream keeps of a tool call; more is cut before it is sent.
INPUT_CHARS = 4000
OUTPUT_CHARS = 8000
TURN_CHARS = 20000

PROMPT = (
    "OmniMem is your long-term memory across sessions and projects. What it holds that bears "
    "on a message is recalled for you before the turn. Before proposing a library, tool or "
    "approach, call omnimem_warn_if_abandoned with its name: if it warns, say so and take the "
    "approach that worked instead. When you reach a decision, fix a bug that wasn't obvious or "
    "learn a constraint or a preference, store it with omnimem_remember. Use omnimem_recall "
    "to look something up yourself."
)

TOOLS = [
    {
        "name": "omnimem_recall",
        "description": (
            "Search OmniMem, the long-term memory, for what is already known: decisions, bugs "
            "and their fixes, constraints, preferences, and approaches that were tried and "
            "abandoned (those come first, as warnings). Fewer results than asked for, or none, "
            "means nothing relevant is stored."
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to look for, in plain words."},
                "top_k": {"type": "integer", "description": "The most results wanted (default 5)."},
                "all_projects": {
                    "type": "boolean",
                    "description": "Search every project, not only this one.",
                },
            },
            "required": ["query"],
        },
    },
    {
        "name": "omnimem_remember",
        "description": (
            "Store something worth knowing in a later session: a decision and why, a bug with "
            "its cause and fix, a constraint, a preference. One thing per call, written so it "
            "stands on its own."
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "content": {"type": "string", "description": "What to remember."},
                "tags": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "A few tags: the stack (rust, docker) and the kind (decision, gotcha, bug-fix).",
                },
                "namespace": {
                    "type": "string",
                    "enum": ["episodic", "knowledge", "preference"],
                    "description": "episodic: what happened (default). knowledge: a fact or rule. preference: how the person likes things done.",
                },
            },
            "required": ["content"],
        },
    },
    {
        "name": "omnimem_warn_if_abandoned",
        "description": (
            "Check whether a library, tool or approach was already tried and abandoned, before "
            "suggesting or agreeing to it. Returns what was abandoned, why, and what worked "
            "instead, or says it is clear."
        ),
        "parameters": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "The name of the library, tool or approach."}
            },
            "required": ["query"],
        },
    },
]


class McpError(Exception):
    """OmniMem answered, and the answer was an error."""


class McpClient:
    """Just enough MCP over streamable HTTP to call a tool."""

    def __init__(self, url: str, token: str = "") -> None:
        self.url = url
        self.token = token
        self._session: Optional[str] = None
        self._lock = threading.Lock()
        self._next_id = 0

    def _post(self, body: dict, timeout: float) -> Optional[dict]:
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
        }
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        if self._session:
            headers["Mcp-Session-Id"] = self._session
            headers["MCP-Protocol-Version"] = PROTOCOL
        request = urllib.request.Request(
            self.url, data=json.dumps(body).encode("utf-8"), headers=headers, method="POST"
        )
        with urllib.request.urlopen(request, timeout=timeout) as response:  # noqa: S310 - the person's own URL
            session = response.headers.get("Mcp-Session-Id")
            if session:
                self._session = session
            wanted = body.get("id")
            if wanted is None:
                return None
            kind = response.headers.get("Content-Type", "")
            if "text/event-stream" not in kind:
                return json.loads(response.read().decode("utf-8"))
            # The answer is one of the stream's events: the one with our id.
            data: list[str] = []
            for raw in response:
                line = raw.decode("utf-8", "replace").rstrip("\r\n")
                if line.startswith("data:"):
                    data.append(line[5:].lstrip())
                elif not line and data:
                    try:
                        message = json.loads("\n".join(data))
                    except ValueError:
                        message = None
                    data = []
                    if isinstance(message, dict) and message.get("id") == wanted:
                        return message
            # The stream may end on its last event, with no blank line after.
            if data:
                try:
                    message = json.loads("\n".join(data))
                except ValueError:
                    message = None
                if isinstance(message, dict) and message.get("id") == wanted:
                    return message
        raise McpError("OmniMem closed the connection without answering")

    def _request(self, method: str, params: dict, timeout: float) -> dict:
        self._next_id += 1
        answer = self._post(
            {"jsonrpc": "2.0", "id": self._next_id, "method": method, "params": params}, timeout
        )
        if not isinstance(answer, dict):
            raise McpError("OmniMem's answer wasn't one")
        if answer.get("error"):
            raise McpError(str(answer["error"].get("message", answer["error"])))
        return answer.get("result") or {}

    def _open(self, timeout: float) -> None:
        self._session = None
        self._request(
            "initialize",
            {
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "hermes-omnimem-provider", "version": "1"},
            },
            timeout,
        )
        self._post({"jsonrpc": "2.0", "method": "notifications/initialized"}, timeout)

    def call(self, tool: str, arguments: dict, timeout: float, wait: Optional[float] = None) -> Any:
        """Call a tool and give back what it returned, as JSON where it is JSON.

        With `wait`, give up (McpError) rather than wait longer than that for
        another call on this client to finish.
        """
        if not self._lock.acquire(timeout=-1 if wait is None else wait):
            raise McpError("OmniMem is busy with another call")
        try:
            for attempt in (0, 1):
                try:
                    if self._session is None:
                        self._open(timeout)
                    result = self._request(
                        "tools/call", {"name": tool, "arguments": arguments}, timeout
                    )
                    break
                except urllib.error.HTTPError as error:
                    # A session the server has forgotten (it restarted): once more, from the start.
                    if attempt == 0 and error.code in (400, 404) and self._session:
                        self._session = None
                        continue
                    raise
        finally:
            self._lock.release()
        text = "\n".join(
            part.get("text", "")
            for part in result.get("content") or []
            if isinstance(part, dict) and part.get("type") == "text"
        )
        if result.get("isError"):
            raise McpError(text or "the tool failed")
        try:
            return json.loads(text)
        except ValueError:
            return text


def _clip(text: Any, limit: int) -> str:
    """At most `limit` characters, cut where a word ends. A run with no
    break in it that is longer than that (a key, a token) is left out rather
    than cut, so no part of one is ever sent on its own."""
    text = text if isinstance(text, str) else json.dumps(text, ensure_ascii=False)
    if len(text) <= limit:
        return text
    head = text[:limit]
    breaks = [match.start() for match in re.finditer(r"\s", head)]
    if not breaks or breaks[-1] == 0:
        return "[…]"
    return head[: breaks[-1]].rstrip() + " […]"


# What OmniMem takes as a project's name.
PROJECT_NAME = re.compile(r"[A-Za-z0-9._ -]{1,200}")


def _project_name(text: Any) -> str:
    """A project name OmniMem will take, or none: never one changed to fit,
    which could file two folders' memories as one project."""
    text = str(text or "").strip()
    return text if PROJECT_NAME.fullmatch(text) else ""


def _words(content: Any) -> str:
    """A message's words: a message with an attachment is a list of parts."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n\n".join(
            part.get("text", "")
            for part in content
            if isinstance(part, dict) and part.get("type") == "text" and part.get("text")
        )
    return ""


def session_turns(messages: list) -> list:
    """Hermes's messages (OpenAI's shape) as the turns OmniMem's submit_session_log takes."""
    # A result without an id answers no call in particular.
    results = {
        message["tool_call_id"]: _words(message.get("content"))
        for message in messages
        if isinstance(message, dict)
        and message.get("role") == "tool"
        and message.get("tool_call_id")
    }
    turns: list = []
    for message in messages:
        if not isinstance(message, dict):
            continue
        role = message.get("role")
        if role not in ("user", "assistant"):
            continue
        said = _words(message.get("content")).strip()
        calls = message.get("tool_calls") or []
        if said:
            turns.append({"role": role, "text": _clip(said, TURN_CHARS)})
        for call in calls if isinstance(calls, list) else []:
            function = (call or {}).get("function") or {}
            name = function.get("name")
            if not name:
                continue
            arguments = function.get("arguments")
            if isinstance(arguments, str):
                try:
                    arguments = json.loads(arguments)
                except ValueError:
                    pass
            asked = arguments
            if isinstance(arguments, dict):
                asked = arguments.get("command") or arguments.get("path") or arguments
            turn = {"role": "assistant", "text": "", "tool": name, "input": _clip(asked, INPUT_CHARS)}
            call_id = call.get("id")
            output = results.get(call_id) if call_id else None
            if output is not None:
                turn["output"] = _clip(output, OUTPUT_CHARS)
                failed = False
                try:
                    parsed = json.loads(output)
                except ValueError:
                    parsed = None
                if isinstance(parsed, dict):
                    code = parsed.get("exit_code")
                    if isinstance(code, int) and not isinstance(code, bool):
                        turn["exit_code"] = code
                        failed = code != 0
                    failed = failed or bool(parsed.get("error")) or parsed.get("success") is False
                turn["outcome"] = "error" if failed else "ok"
            turns.append(turn)
    return turns


def recalled_text(hits: Any, project: str) -> str:
    """What a recall found, as the few lines a turn is given."""
    if not isinstance(hits, list):
        return ""
    lines: list[str] = []
    for hit in hits:
        if not isinstance(hit, dict) or hit.get("weak_match"):
            continue
        text = hit.get("content") or ""
        # A notice is about the search, not something it found.
        if not text or str(hit.get("result_type", "")).endswith("_notice"):
            continue
        marks = []
        if hit.get("result_type") == "abandoned_warning":
            marks.append("tried and abandoned")
        if hit.get("caveat"):
            marks.append("unconfirmed")
        if hit.get("project") and hit.get("project") != project:
            marks.append(f"from {hit['project']}")
        mark = f" ({', '.join(marks)})" if marks else ""
        lines.append(f"- {_clip(text, RECALLED_CHARS)}{mark}")
        if len(lines) >= RECALLED:
            break
    if not lines:
        return ""
    where = f" for {project}" if project else ""
    return f"From OmniMem, your long-term memory{where}:\n" + "\n".join(lines)


def read_config(hermes_home: str) -> dict:
    try:
        with open(Path(hermes_home) / CONFIG_FILE, encoding="utf-8") as file:
            config = json.load(file)
        return config if isinstance(config, dict) else {}
    except (OSError, ValueError):
        return {}


class OmniMemProvider(MemoryProvider):
    def __init__(self) -> None:
        self._client: Optional[McpClient] = None
        # Background writes have a connection of their own, so a slow one
        # never holds up the recall before a turn.
        self._writer: Optional[McpClient] = None
        self._project = ""
        self._session_id = ""
        self._session_logs = False
        self._primary = True
        self._threads: list[threading.Thread] = []
        # Hermes may call hooks from more than one thread.
        self._threads_lock = threading.Lock()

    @property
    def name(self) -> str:
        return NAME

    def is_available(self) -> bool:
        # OmniMem's own address is the default, so there is nothing that must be set first.
        return True

    def initialize(self, session_id: str, **kwargs) -> None:
        home = kwargs.get("hermes_home") or ""
        config = read_config(home) if home else {}
        url = str(config.get("url") or DEFAULT_URL).strip()
        token = (get_secret(TOKEN_ENV) or "").strip()
        self._client = McpClient(url, token)
        self._writer = McpClient(url, token)
        self._session_id = session_id or ""
        self._session_logs = str(config.get("session_logs", "off")).lower() in ("on", "true", "1")
        self._primary = kwargs.get("agent_context") in (None, "", "primary")
        project = _project_name(config.get("project"))
        if not project and kwargs.get("cwd"):
            project = _project_name(Path(str(kwargs["cwd"])).name)
        self._project = project

    def system_prompt_block(self) -> str:
        return PROMPT

    def _call(self, tool: str, arguments: dict, timeout: float, wait: Optional[float] = None) -> Any:
        if self._client is None:
            raise McpError("OmniMem isn't set up for this session")
        return self._client.call(tool, arguments, timeout, wait)

    def _write(self, tool: str, arguments: dict) -> Any:
        if self._writer is None:
            raise McpError("OmniMem isn't set up for this session")
        return self._writer.call(tool, arguments, WRITE_SECONDS)

    def prefetch(self, query: str, *, session_id: str = "") -> str:
        query = (query or "").strip()
        if len(query) < 12 or self._client is None:
            return ""
        arguments: dict = {"query": _clip(query, 2000), "top_k": RECALLED}
        if self._project:
            arguments["project_filter"] = self._project
        try:
            hits = self._call("recall", arguments, RECALL_SECONDS, wait=RECALL_SECONDS)
            return recalled_text(hits, self._project)
        except Exception as error:  # never a reason to hold a turn up
            logger.debug("OmniMem recall failed: %s", error)
            return ""

    def get_tool_schemas(self) -> list:
        return TOOLS

    def handle_tool_call(self, tool_name: str, args: dict, **kwargs) -> str:
        args = args or {}
        try:
            if tool_name == "omnimem_recall":
                arguments = {"query": str(args.get("query", "")), "top_k": int(args.get("top_k") or 5)}
                if self._project and not args.get("all_projects"):
                    arguments["project_filter"] = self._project
                result = self._call("recall", arguments, WRITE_SECONDS)
            elif tool_name == "omnimem_remember":
                arguments = {
                    "content": str(args.get("content", "")),
                    "namespace": args.get("namespace") or "episodic",
                }
                if self._project:
                    arguments["project"] = self._project
                if isinstance(args.get("tags"), list):
                    arguments["tags"] = [str(tag) for tag in args["tags"]][:20]
                result = self._call("remember", arguments, WRITE_SECONDS)
            elif tool_name == "omnimem_warn_if_abandoned":
                result = self._call(
                    "warn_if_abandoned", {"query": str(args.get("query", ""))}, WRITE_SECONDS
                )
            else:
                return json.dumps({"error": f"OmniMem has no tool called {tool_name}"})
        except Exception as error:
            return json.dumps({"error": f"OmniMem: {error}"})
        return json.dumps(result if isinstance(result, (dict, list)) else {"result": result})

    def _background(self, name: str, work) -> None:
        def run() -> None:
            try:
                work()
            except Exception as error:
                logger.warning("OmniMem %s failed: %s", name, error)

        thread = spawn_context_thread(run, name=f"omnimem-{name}")
        with self._threads_lock:
            self._threads = [kept for kept in self._threads if kept.is_alive()]
            self._threads.append(thread)
        thread.start()

    def on_memory_write(self, action: str, target: str, content: str, metadata: Optional[dict] = None) -> None:
        # Only what is added: a replacement or a removal names text, not the memory it became here.
        if action != "add" or not self._primary or not (content or "").strip():
            return
        arguments: dict = {
            "content": content.strip(),
            "namespace": "preference" if target == "user" else "episodic",
            "tags": ["hermes", "hermes-memory"],
            "provenance": "concluded",
        }
        # MEMORY.md and USER.md belong to the whole profile, not to the folder
        # this session started in, so neither is filed under a project.
        self._background("remember", lambda: self._write("remember", arguments))

    def on_session_switch(self, new_session_id: str, **kwargs) -> None:
        self._session_id = new_session_id or self._session_id

    def on_session_end(self, messages: list) -> None:
        if not self._session_logs or not self._primary:
            return
        turns = session_turns(messages or [])
        if not any(turn.get("tool") for turn in turns) and len(turns) < 2:
            return
        # OmniMem takes at most MAX_TURNS; the end of a session is what it learns from.
        arguments: dict = {"client": "hermes", "turns": turns[-MAX_TURNS:]}
        if self._session_id:
            arguments["session_id"] = self._session_id
        if self._project:
            arguments["project"] = self._project
        self._background("session-log", lambda: self._write("submit_session_log", arguments))

    def shutdown(self) -> None:
        # A write in flight (a session log handed over as Hermes closes) gets
        # as long as a write is allowed, or it would be cut off mid-request.
        deadline = time.monotonic() + WRITE_SECONDS
        with self._threads_lock:
            threads, self._threads = self._threads, []
        for thread in threads:
            thread.join(timeout=max(0.0, deadline - time.monotonic()))

    def get_config_schema(self) -> list:
        return [
            {
                "key": "url",
                "description": "OmniMem's MCP address",
                "default": DEFAULT_URL,
            },
            {
                "key": "token",
                "description": "OmniMem's access token (MCP_AUTH_TOKEN), if it has one",
                "secret": True,
                "required": False,
                "env_var": TOKEN_ENV,
            },
            {
                "key": "project",
                "description": "Project to file memories under (empty: the folder a session works in)",
                "default": "",
            },
            {
                "key": "session_logs",
                "description": "Hand finished sessions to OmniMem's daydream (on when OmniMem is on another machine; on this one its hook already does)",
                "default": "off",
                "choices": ["off", "on"],
            },
        ]

    def save_config(self, values: dict, hermes_home: str) -> None:
        keep = {key: values[key] for key in ("url", "project", "session_logs") if key in values}
        path = Path(hermes_home) / CONFIG_FILE
        path.parent.mkdir(parents=True, exist_ok=True)
        current = read_config(hermes_home)
        current.update(keep)
        partial = path.with_name(path.name + ".partial")
        partial.write_text(json.dumps(current, indent=2) + "\n", encoding="utf-8")
        os.replace(partial, path)


def register(ctx) -> None:
    # A new one each time: an instance belongs to one profile.
    ctx.register_memory_provider(OmniMemProvider())
