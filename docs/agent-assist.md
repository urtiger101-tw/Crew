# Agent assist: guide, doctor, clips and attention

Commands for terminal agents (claude, codex, agy, sigma, gemini, ...) and the person
working with them. None of them starts a daemon by itself. With `--json`, success prints
`{"result": ...}` on stdout; API failures print `{"error": {"code", "message"}}` on stderr
(exit 1); usage errors exit 2.

給終端代理（claude、codex、agy、sigma 等）與使用者的指令：代理看 `crew guide`，
環境檢查用 `crew doctor agents`，貼上的圖片路徑與文字用 `crew clip` 管理，
哪個窗格在等你回應用 `crew attention` 查看或跳過去。

## `crew guide [AGENT] [--json]`

Prints the commands an agent should run: report `blocked` before it asks the user,
`working` when it resumes and `done` when finished, then how to read clips and other
agents. Known agents get a hook note:

| Agent | How status reaches Crew |
| --- | --- |
| claude | Claude Code hooks: `Notification` → blocked, `UserPromptSubmit` → working, `Stop` → done |
| codex | `notify` appends a JSON argument: wrap it in a script that runs the done report |
| agy, sigma, others | put the report commands in the agent's instructions (AGENTS.md, system prompt) |

The reports use the generic contract of `crew integration report AGENT EVENT --source ID`;
see `crew integration --help`. Nothing is installed into another product's settings.

## `crew doctor agents [--json]`

Checks `crew` on PATH, `CREW_PANE_ID`, the daemon (only if already running; its version
must match), a writable clip store, and which agent CLIs are on PATH (a file check, nothing
is executed). Exit 0 when Crew is usable from here, 1 otherwise; a missing pane is advice.

## `crew clip`

A durable list of what the user pastes for agents.

```sh
crew clip add "C:\Users\me\Pictures\bug 1.png"     # quotes from "Copy as path" are fine
crew clip add file:///home/me/shot.png --copy      # --copy keeps a private copy
crew clip add --text "the error I saw" --label ask
git diff | crew clip add --stdin
crew clip add --clipboard-image                    # Windows: clipboard image -> PNG
crew clip list [--kind image|file|text] [--json]
crew clip path last                                # agents: newest image or file path
crew clip show c3
crew clip paste c3 --pane p2                       # types it into the pane, no Enter
crew clip rm c3 | crew clip rm --all
```

- One argument may hold several paths, one per line (multi-select "Copy as path").
- Paths are checked when added; `list` marks entries whose file has since disappeared.
- `paste` quotes a path that contains spaces and never presses Enter. Inside a Crew pane
  `--pane` defaults to it. Control characters are removed. Multi-line text is pasted only
  when the program enabled bracketed paste (agent prompts, editors); a plain shell refuses
  it with `invalid_argument`, because each newline would run as Enter.
- A missing ID exits 1 (`clip_error`); `crew clip path last` skips text entries.
- `rm` deletes only copies made with `--copy`, never the original file.
- Store: `$CREW_CLIP_HOME`, else `<data_local_dir>/crew/clips` (`index.json` and `files/`).
  Failures carry the error code `clip_error`.

## `crew attention`

Lists agents whose status is `blocked` (waiting for your reply) first, then `done`
(finished, not yet seen), with workspace, tab, label and the agent's message.

```sh
crew attention                       # human list
crew attention --json                # {"blocked": N, "done": M, "agents": [...]}
crew attention --check               # exit 3 when any agent is blocked
crew attention --watch --bell        # one line (and a bell) whenever an agent starts waiting
crew attention focus                 # jump to the first waiting agent; or: focus p4 / NAME
```

`--watch --json` prints one object per line: `{"event": "waiting", "agent": {...}}` or
`{"event": "cleared", "pane_id": ..., "was": ...}`. `--interval-ms` (minimum 100) and
`--max-events N` control polling and when to stop. Inside Crew the same panes are reached
with prefix + Tab.

## Detection

`agy` and `sigma` are recognized by process detection and `crew integration doctor`, next
to the existing agents. Detection is a kind hint only; `blocked` still needs a report.
