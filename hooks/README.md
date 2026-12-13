# Alejandría Hook & Client Templates

Optional, ready-to-copy templates for connecting coding agents to your local Alejandría server (`http://127.0.0.1:8090/mcp`) and nudging them to file session records at the end of a task.

Alejandría's background watcher works without hooks—everything here is optional and read-only toward your repositories.

## Files

| File | Purpose |
| --- | --- |
| `AGENTS.snippet.md` | Short instructions block to paste into a project's `AGENTS.md`, `CLAUDE.md`, or `GEMINI.md` (replace `<project-slug>`). |
| `claude-code.settings.json` | Valid JSON snippet adding a non-blocking `Stop` hook to `.claude/settings.local.json` or `~/.claude/settings.json`. |
| `claude-code-stop.ps1` | Windows PowerShell script run by the Claude Code `Stop` hook; checks that Alejandría is reachable and reminds you to file `registrar_acta` without blocking exit (`exit 0`). |
| `claude-code-stop.sh` | POSIX shell equivalent of `claude-code-stop.ps1` for Linux/macOS/WSL. |
| `codex.config.toml` | MCP server configuration block for `~/.codex/config.toml`. |
| `opencode.mcp.json` | Remote MCP server block for OpenCode configuration (`opencode.json`). |

## Quick setup

1. Make sure Alejandría is initialized (`alejandria init --project <path>`) and running (`alejandria servir`).
2. Paste `AGENTS.snippet.md` into your repository's `AGENTS.md` / `CLAUDE.md`, replacing `<project-slug>` with the project slug from `datos/biblioteca/<slug>/proyecto.toml`.
3. Optionally merge `claude-code.settings.json` into your Claude Code settings and update the path to `claude-code-stop.ps1` (or `claude-code-stop.sh` on Linux/macOS).
4. Set `ALEJANDRIA_URL` if your server listens on a non-default loopback port (default: `http://127.0.0.1:8090`).
