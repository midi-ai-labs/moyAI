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
  <a href="https://github.com/midi-ai-labs/moyAI/releases">Downloads (Desktop 4.0.0)</a> ·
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

moyAI is a coding agent that can explore your project, edit files and run commands. Ask it to reproduce a failure, fix the cause and run the tests. The new monochrome interface shows progress, file diffs and test results.

**Desktop 4.0.0 is codenamed FRE**, short for Formal Reasoning Engine. Formal verification is experimental and off by default. We are still evaluating whether it improves the quality of the work. You can leave it off for everyday tasks.

## Desktop and Hub

| Use case | Windows x64 packages |
| --- | --- |
| Work on one PC | Look for `moyAI-4.0.0-x64.msi` (about 291 MB) in [Desktop releases](https://github.com/midi-ai-labs/moyAI/releases). WebView2 is required. |
| Share models or work across a team | Install `moyAI-Hub-1.3.0-x64.msi` from [Hub releases](https://github.com/midi-ai-labs/moyAI-Hub/releases) on the management PC. Install Desktop on each PC that submits or runs work. **Update Hub first.** |

We have not yet tested a clean install on a different PC. See the [Windows guide](docs/user/windows-setup.md) for installation, updates, removal and the ZIP option. The linked user guides are in Japanese.

## Quick Start

To work on your own PC, follow these four steps.

1. **Start a model.** Use a server such as LM Studio and check its URL and API type. moyAI does not download or start models.
2. **Open Desktop.** Run the MSI and approve the Windows administrator prompt. Select **moyAIを開く** (Open moyAI) when installation finishes. Use **moyAI** in the Start menu next time.
3. **Connect.** Select **自分のPCで使う** (Use on my PC). Enter the URL and API type. Choose **モデル一覧を読み込む** (Load model list) or enter a model ID. Check **操作の承認** (Operation approval), then select **設定を保存してmoyAIを開く** (Save settings and open moyAI).
4. **Ask for work.** Click the folder with a plus sign next to **プロジェクト** (Projects) on the left. Choose a working folder and send your request. Open files and diffs in **出力** (Output) on the right.

For a team, have an administrator [set up Hub](https://github.com/midi-ai-labs/moyAI-Hub/blob/main/docs/team-preparation.md). Open `hub-config.moyai-join` on each PC and [request to join](docs/user/getting-started.md#チームで使う). A PC that only submits requests needs neither a local AI server nor an execution folder.

## What else you can do

- Use **Side Chat** to ask about the conversation without changing the main task.
- Ask the agent to share the investigation with **subagents**.
- Use **project instructions and Skills** to set project rules in `AGENTS.md` and document reusable procedures in `SKILL.md`.
- Connect **external MCP tools** over HTTP for the agent to use.
- Send PDFs and Word documents to **Docling** for conversion to Markdown or other formats.
- Request a **[security review](docs/security-review.md)** by specifying what to check and what concerns you.

## Working with the agent

- Split large jobs into parts you can check, such as investigating the cause and then testing a fix. That gives you a chance to adjust the plan. The agent’s final review does not guarantee a correct result. Check the diffs and test results.
- There are two approval modes. **代理で承認** (Approve for me) keeps workspace protection active and uses a separate AI review for operations that need it. Only **フルアクセス** (Full access) removes that protection and runs operations with the current Windows user’s permissions. See [skipped operations and protection limits](docs/user/getting-started.md#操作の許可).
- Closing the window with × leaves work running. Stopping a task does not undo changes already made to files.

## Additional AI requests

Both features below are on by default. Your provider may charge for the extra requests.

| Feature | How it works and how to turn it off |
| --- | --- |
| Project memory | Carries decisions and corrections into new chats in the same project on this PC. Under **設定** (Settings) → **メモリ** → **メモリの設定**, turn off **メモリを使う** (Use memory). |
| Next request suggestions | After a local task, a suggestion may appear in the empty composer. Press Tab to insert it. It runs only when you send it. In **設定** (Settings), select **ウィンドウ** under **画面設定** and turn off **次の依頼の候補を出す** (Suggest the next request). |

The user guide covers [what is sent to the AI](docs/user/getting-started.md#メモリと次の依頼の候補) and [how formal verification works and what it can check](docs/user/getting-started.md#形式検証モードを使う).

## CLI and TUI

The MSI puts the executables in `%ProgramFiles%\moyAI\Desktop\app\bin`. Open PowerShell in your working folder and run either command.

```powershell
& "$env:ProgramFiles\moyAI\Desktop\app\bin\moyai.exe" run --dir . "Explain the main modules in this project"
& "$env:ProgramFiles\moyAI\Desktop\app\bin\moyai.exe" tui --dir .
```

## Development and Verification

[Example configuration](config.example.toml) · [Windows sandbox tests](docs/testing-windows-sandbox.md) · [GUI automation](tests/desktop_e2e/GUI_AUTOMATION.md) · [Building packages](docs/user/windows-setup.md#配布を作る担当者向け)

moyAI includes its own writing and editing instructions informed by the editorial principles of [yomiyasu](https://github.com/nanaism/yomiyasu).

## License

Original moyAI code is licensed under [MIT](LICENSE). Copyright (c) 2026 Hideyoshi Takahashi. `midi-ai-labs` is this personal project's GitHub namespace.
