# Project actions

Use **Add action** in the thread toolbar to save a build, test, setup, or dev
command. Enter a name and a command, then choose an icon. Kiln stores actions
locally for the project. You can use them across its checkouts immediately.

Click the action in the toolbar to run it. The arrow beside it opens the rest
of the actions, their shortcuts, and controls to edit them or set a different
primary action. The menu also lets you configure app defaults for all projects.
You can search for an action by name in the command palette.

Each checkout has its own live terminal output. Choose **View output** in the
Run menu to reopen it. The output shows the exit status and lets you stop or
retry the command. Hiding the output leaves the command running.

## Advanced options

| Option | Behavior |
| --- | --- |
| Setup | **Wait** holds the first agent request until setup succeeds. **Background** lets the agent start while setup runs. Kiln runs setup for worktrees you create from the checkout menu. |
| On settle | **Run** runs the command when you settle a thread in its worktree. Kiln runs these commands one at a time in name order. On success it closes the output. On failure it keeps the output and stops the sequence. **Stop** stops a command started by the thread being settled. |
| Shortcut | Slots 1–3 use Cmd+Option+number on macOS and Ctrl+Alt+number on Windows and Linux. |
| Preview URL | Opens an HTTP or HTTPS address in the side-panel browser when the command starts on macOS or Linux. |

Before the first run, review the command and choose **Trust and run**.
This grants permission for that definition in the current project, including
any automatic runs it declares. Edits require fresh approval. Commands run
with your local account’s access. Choose **Revoke project trust** in the Run
menu to clear approvals.

If setup needs approval, find it in the Run menu. If setup fails, retry it from
its output, then resume the held request from the conversation. You can run
setup manually in any existing checkout.

If a checkout already contains `.kiln/commands.json`, Kiln also reads its
actions. A local action overrides an app default of the same name, followed by
the checkout definition. The highest layer that defines setup or claims a
shortcut gets that role or slot.

## Browser tabs on Linux

Open a tab with `Ctrl+T`, enter an address or a local port such as `3000`,
and press Enter. If the dev server is still starting, reload once it is ready.
Press Escape from the page to return to the composer.

Kiln uses Chromium or Google Chrome from `PATH`. The Nix package and dev
shell include Chromium. Each tab uses a temporary browser profile. Closing
the tab discards its cookies and site storage. Kiln keeps the address for
reopening. Downloads and requests for device permissions are denied.

## Agent control on Linux and macOS

Codex, Claude Code, and OpenCode can use browser tabs in their own thread.
Ask the agent to open a local page, check a form, or try a phone viewport.
When it clicks, hovers, types into a field, or selects an option, a labeled
arrow briefly marks the target. It leaves your mouse pointer in place.

Choose **Take control** to block agent actions on that tab. The agent can
still inspect the page, request screenshots, and wait for changes. On Linux,
choose **Allow agent** to hand the tab back. On macOS, click the hand icon.
