# Kiln

A desktop control plane for coding agents, written in Rust with [GPUI](https://www.gpui.rs).

Kiln runs agents as local processes and gives you one place to start, watch, approve, and review their work.

> [!WARNING]
> Kiln is alpha. Expect missing features, rough edges, and breaking changes.

![Kiln showing fictional coding threads for Outlap, Mulsanne, and Kiln](assets/screenshot.png)

## Installing

Download Kiln for macOS, Windows, or Linux from [Releases](https://github.com/fstabber/kiln/releases), or run it with Nix:

```sh
nix run github:fstabber/kiln
```

See [installing and updating](docs/releases.md) for each platform's package and how updates work.

Install and sign in to the CLI for the agent you want to use and make sure it is on your `PATH`. Kiln uses `claude` for Claude Code, the local `codex app-server` for Codex, `opencode acp` for OpenCode, and `agy acp` for Google Antigravity. OpenCode uses its own permission rules and sends approval requests to Kiln.

Antigravity uses the official [Antigravity CLI](https://antigravity.google/docs/cli/acp/). Install a version with ACP, sandboxing, and the telemetry opt-out. The CLI handles sign-in and checks account eligibility. Select **Antigravity** in the model picker to load and choose from the models available to your account. Antigravity's own permission rules determine which actions require approval. Its account and plan restrictions apply when using the CLI through Kiln. [Google Antigravity Terms](https://antigravity.google/terms/)

To use another agent that speaks the Agent Client Protocol, add it under **Settings → Providers → Local ACP agents**. See [local ACP agents](docs/acp-agents.md).

The command palette (`Cmd+K`, or `Ctrl+K` on Windows and Linux) lists every command. See [keyboard shortcuts](docs/shortcuts.md) for the full set.
Use [project commands](docs/project-commands.md) to set up worktrees and run builds, tests, and dev servers from Kiln.

Use the [Changes panel](docs/review.md) to review patches, commit, push, and follow a pull request from its thread.

To keep agents working while your computer sleeps, run [Kiln Server](docs/server.md) on a Linux machine of your own. Devices pair with it directly, with no account or relay.

## Privacy

- No analytics, crash reports, or remote config.
- Projects and threads are stored on your machine.
- Release builds ask GitHub Releases for new versions, sending no identifiers. You can turn this off in Settings.
- Kiln disables Claude Code telemetry and non-essential traffic, and Codex analytics and feedback. Agents still send prompts and the context they read to their model providers.
- Kiln starts Antigravity with optional telemetry disabled and its terminal sandbox enabled. Google still processes interactions to provide and safeguard the service. [Antigravity data policy](https://antigravity.google/terms/)
- Kiln turns off OpenCode's update checks and automatic session sharing. OpenCode still sends your prompts and the context it reads to the providers you signed in to.
- Local ACP agents run only the command you enter. Kiln does not download them, look them up in a registry, or sandbox them.

## Building from source

With [Nix](https://nixos.org), run `nix develop` (or `direnv allow`) to get the toolchain and the Linux system libraries. Without Nix, install a recent Rust toolchain and, on Linux, the libraries GPUI depends on. On macOS you also need Xcode and its Metal Toolchain:

```sh
xcodebuild -downloadComponent MetalToolchain
```

Then build and launch:

```sh
cargo run -p kiln-app
```

The message composer underlines misspelled words. Right-click an underlined word
to choose a replacement. US English is built in. Open **Settings → Spell check
languages** to download additional dictionaries. You can enable several
languages at once, and checking runs offline.

Type `/` in the composer for commands and `$` for skills. Arrow keys choose,
Tab or Enter accepts, and Escape closes the menu. Kiln's own `/goal`,
`/compact` and `/clear` work with every agent; `/clear` starts a fresh agent
session in the same thread. The other commands and the skills come from the
agent, which Kiln asks locally. Commands typed while a turn runs wait for it to
finish, except `/goal`, `/side` and `/btw`. `/side <message>` (or `/btw`) opens a side chat:
a thread of its own that continues from the current one, with the same agent, model
and permissions, even while a turn runs. It opens as a tab in the right panel beside
the main thread and stays out of the sidebar. **Add to chat** puts its conversation in
the main thread's next message, and the thread details card lists a thread's side chats.
Side chats copy the agent's session for Claude and Codex, and recap the conversation
for OpenCode. To keep skills out of the `/` menu, open **Settings →
Composer**.

## Development

| Crate | Contents |
| --- | --- |
| `crates/kiln-core` | Domain model, permission policy, and saved state |
| `crates/kiln-agent` | Adapters that run agents as child processes |
| `crates/kiln-app` | The GPUI application (binary `kiln`) |
| `crates/kiln-server` | The headless, self-hosted server (binary `kiln-server`) |

Run `cargo clippy --all-targets` and `cargo test` before committing. Set `KILN_STATE_DIR` to a scratch folder to keep development runs away from your real data.

## License

[Apache-2.0](LICENSE)

## Acknowledgments

Kiln is heavily inspired by [T3 Code](https://github.com/pingdotgg/t3code).

All spelling dictionaries come from
[LibreOffice Dictionaries](https://github.com/LibreOffice/dictionaries). The
composer bundles US English; see its
[copyright and license notices](crates/kiln-app/assets/dictionaries/README_en_US.txt).
Additional dictionaries are downloaded directly from that project and verified
before use.
