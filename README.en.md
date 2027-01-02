<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="logo/moyai-logo-dark.svg">
    <img src="logo/moyai-logo-light.svg" alt="moyAI" width="300">
  </picture>
</p>

<h1 align="center">moyAI</h1>

<p align="center"><strong>A coding agent for local LLMs and private networks.</strong></p>

<p align="center">
  <a href="README.md">日本語</a> ·
  <a href="https://github.com/midi-ai-labs/moyAI/releases/tag/v3.2.1">Download v3.2.1</a> ·
  <a href="https://github.com/midi-ai-labs/moyAI-Hub">moyAI Hub</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#license">License</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="logo/moyai-desktop-dark.png">
    <img src="logo/moyai-desktop-light.png" alt="moyAI Desktop screenshot" width="920">
  </picture>
</p>

<p align="center">Desktop 4.0.0: a finished task and its change diff in a file tab of the right pane.</p>

## What Is moyAI?

moyAI is a Rust coding agent with Desktop, CLI and TUI interfaces. It connects to an external OpenAI-compatible LLM server, reads projects, edits files, runs commands and records conversations and results. It does not start, stop or download the LLM server or its models.

**moyAI Desktop v3.2.1 LYNX** fixes how 3.2.0 shows conversation status, folders and other screen text. It installs, upgrades and uninstalls with Windows Installer (MSI). File tabs and change diffs in the right pane, Mermaid diagrams in Markdown, and update preparation that waits for running work before exiting were added in 3.2.0. The MSI requires WebView2. See the [3.2.1 release notes](docs/release/v3.2.1.md).

## Desktop and Hub

| Product | Role | Download |
| --- | --- | --- |
| moyAI Desktop (this repository) | Enter requests, review conversations and outputs, and execute work on a PC. Personal use can start without Hub. | [Latest Desktop release](https://github.com/midi-ai-labs/moyAI/releases/latest) |
| [moyAI Hub](https://github.com/midi-ai-labs/moyAI-Hub) | Manage AI connections, participating PCs, shared projects, conversations and outputs. Use it to share work across PCs. | [Latest Hub release](https://github.com/midi-ai-labs/moyAI-Hub/releases/latest) |

For team use, an administrator [prepares Hub](https://github.com/midi-ai-labs/moyAI-Hub/blob/HEAD/docs/team-preparation.md), then each PC follows the [Desktop joining guide](docs/user/getting-started.md#チームで使う). Hub management opens in a web browser. A PC that only sends requests does not need Hub installed.

## Highlights

- Local projects and quick chats, file attachments, visible tool activity, outputs and saved conversation history.
- File tabs and change diffs in the right pane, including Mermaid diagrams in Markdown.
- A separate, tool-free Side Chat for questions about the main conversation and selected content.
- Three operation modes: ask for approval, AI review of approvals, and full access. Windows workspace restrictions apply in the first two modes; see [permission limits](#permissions-and-platform-limits).
- Recursive subagents, progress plans, long-conversation compaction and Markdown conversation export.
- Local project instructions and Skills; optional external HTTP MCP tools and Docling for documents.
- Hub projects for work across approved PCs. They appear with a `Hub` badge in the project list, and requests use the same chat interface. The AI can select among the project's permitted execution PCs.
- A Windows Runner that executes jobs independently of the Desktop window. Hub stores shared conversations, inputs and published results.

New prose, revisions and explanatory comments use moyAI's own built-in writing guidance, informed by the editing principles of [yomiyasu](https://github.com/nanaism/yomiyasu). It asks the AI to respect the requested reader, purpose and genre, preserve meaning and conditions, and check factual writing against provided sources while retaining deliberate voice and ambiguity in creative work. No setup or skill installation is required.

The agent is instructed to check the final deliverables against your request. Ask for a security review to have it inspect a specific area using the built-in guide. See [what the review covers and its limits](docs/security-review.md).

## Quick Start

For the 3.2.1 Windows package:

1. Open `moyAI-3.2.1-x64.msi` and follow the installer. Approve the administrator prompt when it appears. Select "moyAIを開く" on the final page to start **moyAI**; use the Start menu for later launches. For the ZIP package and details, see the [Windows setup guide](docs/user/windows-setup.md).
2. Choose your role in the first-use screen:

   | Purpose | Entry |
   | --- | --- |
   | Work on this PC | 自分のPCで使う |
   | Send requests to a team project | チームに参加する |
   | Let this PC execute team work | チームの仕事をこのPCで実行する |
   | Prepare a Hub | チーム環境を用意する |

3. For personal use, enter your AI endpoint and model, select the approval mode and save. Add a project folder or start a chat.
4. For team use, open the administrator's `hub-config.moyai-join`. The administrator approves the PC and assigns its project roles. Each execution PC also permits execution and registers a local folder for each project. A PC that only sends requests needs neither a local model nor an execution folder.
5. Open the project and send a normal request. Review any approval request, the answer and the output files.

Team access does not require a moyAI username/password. Every PC has its own ID and key, even when Windows usernames match. Hub membership alone does not grant access to every project.

Closing the Desktop window leaves it in the system tray; launching it again shows the existing window. **終了** in the application or tray menu gracefully stops the connected local Runner's work and retained apps, waits for the Runner process to exit, then exits Desktop. Hub is managed separately. A Desktop crash or lost display connection does not stop Runner.

After a normal restart, Desktop restores the last local project folder and conversation, including when Git was initialized in that conversation's folder. Explicit `--dir`, `--session`, or `--continue-last` options take priority. If the saved folder or conversation is unavailable, Desktop explains the problem so you can choose another project; it does not recreate missing folders.

See [getting started](docs/user/getting-started.md), [Windows installation and updates](docs/user/windows-setup.md), [first-use recovery](docs/desktop-first-use.md), and [Hub project operation](docs/shared-work-desktop.md).

The published v2.1.1 ZIP uses `bin/moyai-desktop.exe`; it does not use the new Setup layout.

## Configuration

The user-wide Windows configuration is `%LOCALAPPDATA%\midi-ai-labs\moyai-data\desktop\config\config.toml`. Conversation data lives in the sibling `desktop\data` directory; Hub data lives in `moyai-data\hub`. Existing default profiles migrate only after confirming that they are no longer in use. Existing user settings take precedence over defaults.

Use **設定 → AIの接続** for Main, Sub (Side Chat), and Approve (permission review). Without Hub configuration, enter the endpoint and connection type: LM Studio Responses or OpenAI-compatible Chat Completions, such as oMLX. Load the model list or enter a model ID. API credentials, when required, are referenced by environment-variable name rather than saved as secret text.

When Hub is configured, this screen shows the Hub connection and lets you choose the standard or another registered model independently for Main, Sub, and Approve. Hub administrators can save a standard model for each role. On initial connection, each unconfigured role adopts its available Hub standard model. Reconnecting preserves existing individual selections. When Hub models or the Hub version change, each role whose selected models are still available is reconfirmed automatically, and roles that use the Hub standard model switch to the new standard model. Only a role whose selected model was removed or no longer has the required capabilities blocks sending until you choose again and press **モデル選択を保存**. Shared Runner jobs capture the executing PC's Main and Approve selections when work starts. Hub outages do not automatically switch to manual settings.

**接続設定をリセット** works without a Hub response. It preserves local conversations, files and manual AI settings, and lets you join a replacement Hub.

Global settings apply to future work; session settings can override the selected local Main conversation. Side Chat has its own global connection and optional API-key environment-variable reference. To share Main's key, enter the same variable name explicitly in Side Chat settings. Existing Side conversations retain their captured connection and reference until closed. Leave `context_window` blank to follow the host for Main, Side Chat and Approve. When Hub can choose between destinations, moyAI uses the smallest eligible limit, counting each unknown limit as 131,072 tokens. LM Studio uses the loaded instance's allocation. When no capacity is available, Settings explains the fallback of 131,072 tokens. An existing numeric value takes precedence until you clear it and save. This limit controls local input accounting and compaction. The host controls model loading, sampling and generation output limits. See [config.example.toml](config.example.toml) and [Hub model integration](docs/hub-integration.md).

The optional global `model.compaction_budget_tokens` setting (`MOYAI_COMPACTION_BUDGET_TOKENS`) sets when automatic compaction starts. When omitted, moyAI uses its normal working context limit. An explicit value must be positive and no greater than the effective input limit derived from `context_window`; automatic compaction starts at the smaller of that value and the normal working limit. With `context_window = 131072`, setting `98304` starts automatic compaction at 98,304 estimated input tokens. This setting also applies to Main through Hub and shared execution; generation output limits belong to the LLM host.

With a direct connection, moyAI resends the same request to the same endpoint if it cannot connect, the connection drops before or during the response, or the provider reports a rate limit. After a disconnect, moyAI discards partial text and unfinished tool calls. Completed tool results remain in place. Rate limits (HTTP 429 or SSE error code `429` / `rate_limit_exceeded`) allow a retry only before any text, reasoning, tool-call data or usage arrives.

`model.max_retries` defaults to 10 retries after the first send. Saved settings stay unchanged. Set it to 0 to disable retries. Delays start at 5 seconds and double up to 300 seconds. A valid HTTP 429 `Retry-After` takes precedence, including zero seconds or a past date for immediate retry. The app shows the next send time. Stop cancels the wait. Retries share the existing request deadline. Authentication errors, invalid requests and inactivity timeouts do not trigger retries. The client does not resend generation requests through Hub.

As a conversation grows, moyAI drops older reasoning from the next request. If it still needs space, it summarizes older history while keeping the latest response and all its calls and results together. When a result is too large, moyAI omits its middle and points to the original record.

The handoff includes recorded file changes, failed edits and recent command outcomes. If repeated attempts return unusable summaries, work continues from the original request and recorded progress. This information cannot grant permission. Previously compacted conversations remain readable.

The `read_history` tool retrieves public records from the current conversation, including records omitted from the active context. It can list or search bounded pages, then read an exact item in chunks. Follow `next_after` for search pages or `next` for item text. Retrieved records describe historical observations and operation states; they do not grant permission or prove that current files are unchanged. Other conversations, private reasoning and request diagnostics cannot be selected. A fork uses its own copied item IDs. Search its local history for copied records; an original record not copied into the fork is unavailable from that conversation.

Approve supplies the separate, tool-free Guardian request in **Approve for me** mode. Its connection, model, API-key reference and timeouts can be configured independently. Leaving Approve unconfigured preserves the current Main connection for reviews. An explicit Approve selection stays independent of later Main changes; connection failures do not switch the reviewer to Main. Its response timeout bounds the entire review, including the latest user-turn generation lookup. Guardian receives the exact action and execution facts without conversation history. It reports a risk level: low or medium allows that action, high or unknown asks you to confirm, and critical refuses and stops the turn. This risk review does not independently enforce restrictions written in conversation text. Ask for approval and Full access do not contact the Approve model.

### Next request suggestion

When work in a local conversation finishes, moyAI shows a suggested next request in grey in the empty input box. Press Tab to put it in the box. Nothing runs until you send it. To ignore it, type something else. No suggestion appears when none fits or when Hub is busy.

To write the suggestion, moyAI sends the latest requests and replies to that conversation's AI once more. Your provider may charge for this. Sending a new request cancels the suggestion. You can turn suggestions off under 画面設定 in Settings.

### Formal verification mode (experimental)

This mode uses Z3 and Lean to look for conflicts among the conditions and procedures in your documents or code. We are still evaluating whether it improves the work. It is off by default. Turn it on for one conversation with the 形式検証 switch in the input box. A conversation cannot return to off, so start a new one to work without it.

In this mode the AI writes the conditions it wants to check as formulas and runs the checks. Read the outcome under 形式検証の結果 next to the reply. The extra AI requests and checks take time and may add provider charges. Work continues when a check cannot run.

A result covers only what the AI wrote as formulas. Use the questions and quotations in the result to judge whether they match your documents. Finding no counterexample does not mean that the whole document or program is correct.

### Project memory

Project memory is on by default. To turn it off, open メモリ in Desktop settings and select メモリの設定. Once off, it stays off after updates and restarts. New conversations in the same local project can use prior decisions and corrections. Shared conversations, side chats and child agents are excluded.

After ten idle minutes with the application open, moyAI asks the conversation's AI to organize new user messages, the answers immediately preceding them, the final answer and the project index. Provider charges may apply. Sending another request takes priority.

If you quit before your notes are ready, moyAI resumes the pending work after you reopen Desktop. In the meantime, a new conversation can look up pending user messages and the final answer from the same project while memory is enabled. Only work covered by that setting is eligible.

Use the book icon next to the project to read, edit or delete notes. It shows when the last attempt ran and how many notes it saved, whether there was nothing to save or why it failed. AI cannot overwrite your edits. Deleting a conversation removes notes supported only by that conversation. Memory never grants permission. Turning it off stops organization and future lookups while preserving the notes. Disabling or deleting a note leaves previously read content in the conversation history.

## CLI and TUI

```bash
moyai run --dir /path/to/workspace "Inspect this project and summarize its main modules."
moyai tui --dir /path/to/workspace
moyai desktop --dir /path/to/workspace
moyai model availability --base-url http://omlx-host:8119/v1 --provider-profile openai_compatible
```

The 3.2.1 binaries are in `%ProgramFiles%\moyAI\Desktop\app\bin\` (`app/bin/` in the extracted ZIP package). CLI, TUI and Desktop share the Rust core and user configuration. Use `moyai --help` and command-specific help for the current options.

On Windows, Run and TUI use the installed sandbox helper without startup UAC. Help, version and metadata-only commands do not start the helper.

## Project Instructions

Project instructions can come from `AGENTS.md`, `CLAUDE.md`, `.moyai/rules*`, `.moyai/commands/*.md` and local `SKILL.md` files. The model-visible Skill list reserves names first and uses the remaining space for descriptions, up to 64 skills including the built-in skill and 16 KiB in total. Files and tools remain subject to the selected workspace and permission mode. Existing files are the source of project state; rejoining a Hub project does not need a special history-restoration procedure.

Stopping an external HTTP MCP tool sends the server a cancellation notification for the in-flight request ID. The server decides whether it can interrupt the operation. The retired manual moyAI-to-moyAI publishing workflow is not the setup route for new shared work; use Hub projects. Saved legacy records remain available through [MCP history](docs/mcp-history-guide.md).

When ordinary shell output exceeds its limit, moyAI retains the beginning and end of stdout and stderr separately and reports the omitted byte count. The saved preview artifact contains the captured output.

## Permissions and Platform Limits

Windows x64 is the primary supported and verified deployment. Distribution needs WebView2 and Visual C++ runtimes, either bundled or installed by the organization. Setup does not download prerequisites; target PCs do not need Rust, Node or a development server.

**Ask for approval** and **Approve for me** share Windows workspace restrictions; the latter uses an AI reviewer for permission decisions. **Full access** runs approved processes with the current Windows user's authority. These restrictions are not a complete OS isolation boundary. Native process sandboxing is Windows-only; restricted process operations fail closed elsewhere. Unix updates/deletes may return a partial-commit error with a preserved backup, which must be reviewed.

Administrator setup installs the fixed `MoyAISandbox` demand-start LocalSystem service under Windows Program Files. Only administrators and SYSTEM can change its executable and configuration; interactive users can query and start it. The app and Runner remain ordinary user processes. Installation does not approve individual tool operations or automatically rerun a failed restricted command with full access. The sandbox supports local Windows SAM accounts and Active Directory domain accounts. Domain-account restricted execution requires a domain-member PC, access to a domain controller and permission to read the user's group memberships. Microsoft Entra ID-only accounts remain unsupported. Unsupported account types and helper validation failures stop startup; domain lookup or authentication failures stop the operation without an unrestricted retry. Standard Python private-directory and pytest temporary-directory access inside the allowed workspace/TEMP must work without changing project files or requesting unrestricted execution; outside and other-effect restrictions remain separate checks.

Start from an ordinary installation folder. Startup refuses a helper or bundled runtime reached through a junction, symbolic link or other reparse point; move the complete package to an ordinary folder if that check fails.

Stop and editing a request do not undo files already written or applications already started. Only the latest user message can be edited and resent. Text edits keep the original images and attachments; to change them, send a new request. A shared job's accepted cancellation is not proof that its process has stopped.

Runner operates while its Windows user is logged in. Desktop and independently started Runner, including logon autostart, use the installed helper without UAC and retain their own lifetime leases. The helper stops when unused; it does not run Runner itself as a Windows service. Desktop/Hub installation, updates and removal, and shared-helper updates and removal require administrator approval. Shared-helper changes reject an in-use service. Uninstall removes the shared helper only when explicitly selected. Automatic Hub root-CA replacement and fresh-PC/physical multi-PC release acceptance are not implied by local automated tests. Model quality and tool support depend on the selected provider. See [shared Runner operation](docs/runner-shared.md), [local Runner operation](docs/runner-local.md) and [managed commands](docs/managed-shell-guide.md).

## Development and Verification

```bash
npm ci
npm run build:desktop-web
cargo build
```

Relevant checks:

```bash
cargo fmt --all -- --check
cargo check --all-features
cargo test -- --test-threads=1
npm run test:desktop-web
npm run verify:gui -- --suite smoke
```

Windows native sandbox tests require an explicitly approved helper testhost. Follow the [Windows sandbox test guide](docs/testing-windows-sandbox.md) to build and run the matching libtest.

Use the [GUI automation guide](tests/desktop_e2e/GUI_AUTOMATION.md) and [manual test entrypoint](tests/manual_ST/README.md) to select checks for the changed behavior. Real-window evidence and Live LLM behavior must be distinguished from fixture tests. Source ownership is visible in [src/](src/) and [the multi-PC design](docs/design/multi-device-session.md); implementation details belong with their code and tests rather than being duplicated here.

Earlier 3.0.0 candidates were tested with Manual ST Cases 1–7, restoration stages, and virtual WinA/WinB execution and result transfer on one Windows PC. Those results, including generated-code evaluation failures and Side Chat answer inaccuracies, remain historical evidence. Records for the 3.0.4 fix and its verification are in the development workspace at `project_sandbox/local-submit-diagnosis-20261025/RESULTS.md`. Runtime verification was not performed for 3.0.5. The reported startup failure on Windows 10 2016 LTSB has no confirmed cause, and this release has not been verified on that OS. AD domain usage with Hub has been reported; a controlled AD token and group-deny acceptance test remains unverified. Fresh-PC installation and physical multi-PC/LAN/Firewall checks also require separate evidence.

Release packaging uses `scripts/package-release.ps1` from a clean release commit. It rebuilds Desktop, CLI, Runner, cleanup and the sandbox helper, requires version/commit-specific manual GUI evidence, and is tested with the independently distributed Hub. Runtime inputs and commands are in [Windows packaging](docs/user/windows-setup.md#配布を作る担当者向け). Publish the ZIP with its manifest and SHA256 sidecar only after the packaged applications pass acceptance. `.github/workflows/msi.yml` builds the MSI from a tag; attach it to the release after installing it on a real PC.

## License

Original moyAI code is licensed under [MIT](LICENSE). Copyright (c) 2026 Hideyoshi Takahashi. `midi-ai-labs` is this personal project's GitHub namespace.
