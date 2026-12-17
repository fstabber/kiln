# Keyboard shortcuts

`Mod` is `Cmd` on macOS and `Ctrl` on Windows and Linux. Every command below
is also in the command palette (`Mod+K` or `Mod+Shift+P`), which shows its
shortcut. On macOS the menu bar lists them too.

## Threads

| Shortcut | Command |
| --- | --- |
| `Mod+N` | New thread beside the shown one |
| `Mod+Alt+N` | New thread without a project |
| `Mod+1` to `Mod+9` | Go to the first to ninth thread in the sidebar |
| `Mod+Alt+Down` / `Ctrl+Tab` | Next thread in the sidebar |
| `Mod+Alt+Up` / `Ctrl+Shift+Tab` | Previous thread in the sidebar |
| `Mod+[` | Back to the thread shown before |
| `Mod+]` | Forward again after going back |
| `Mod+I` | Thread details |
| `Mod+F` | Find in the conversation |
| `Mod+G` / `Mod+Shift+G` | Next or previous match |
| `Mod+Z` | Undo the last thread action, such as settling or pinning |
| `Esc` | Stop the running turn, when no menu or suggestion is open |

Stopping a turn, renaming a thread, and regenerating its title are also in the
palette, with no shortcut of their own.

## Composer

| Shortcut | Command |
| --- | --- |
| `Mod+L` | Focus the composer |
| `Mod+Shift+M` | Choose the model |
| `Mod+Shift+E` | Choose the reasoning effort and the agent's options |
| `Mod+Shift+A` | Choose permissions |
| `Mod+Shift+X` | Choose the checkout: the project checkout or a worktree |
| `Mod+Shift+B` | Switch the Git branch of the thread's checkout |
| `Mod+Shift+Enter` | Send the first queued message now, as a steer |
| `Mod+Shift+V` | Paste as text, even when it is 32 KiB or more |

Pasting 32 KiB or more of text adds it as a text attachment instead of filling
the draft. The composer holds up to 128 KiB of text.

Each menu opens with the keyboard in it. `Up` and `Down` (or `Tab` and
`Shift+Tab`) move the highlight, `Enter` or `Space` picks, and `Esc` closes. In
the permissions menu, `Left` and `Right` change the highlighted Manual rule. The
model picker opens with its search field focused. Beside the models it lists the
reasoning levels and any other options the agent offers; `Tab` moves between the
models and those options, `Enter` opens an option's values, and `Esc` closes them.

The checkout and branch menus open only for an idle thread in a Git repository.
Switching the branch of the project checkout moves every thread that runs in it,
so Kiln waits until none of them is running. Git refuses a switch that would
overwrite uncommitted work.

## Citing a reply

Select text in an agent reply and click **Cite** in the toolbar above the
selection (below it when there is no room), or press `Tab` to reach the toolbar
and `Enter` to cite. `Esc` dismisses the selection. A selection of more than
8,000 characters shows **Shorten selection** instead.

Each quote becomes a chip in the composer, at the caret, among your text. The
chip shows the quote's comment, or else its first words. Click the chip to
scroll to the reply and mark the quoted passage for a few seconds, and click
its pencil to add or edit a comment (`Enter` saves, `Shift+Enter` adds a line,
`Mod+Enter` saves and sends, `Esc` cancels; up to 8,000 characters). Delete a
chip like a character to remove the quote. A draft holds up to 8 quotes, from
any replies, and keeps them with the thread.

The sent message shows each quote as a card where its chip was, with the passage
among the words around it, and its comment below. Click a card to scroll to the
reply. The agent gets a marker such as `[assistant-quote-1]` in place of each
chip, followed by a block that it is told is reference material and not
instructions:

```
<assistant_citations>
The following citations refer to earlier assistant responses. …
[{"id": "assistant-quote-1", "citation": {"text": "…", "comment": "…"}}]
</assistant_citations>
```

## Side panel

| Shortcut | Command |
| --- | --- |
| `Mod+B` | Show or hide the side panel |
| `Mod+T` | New browser tab |
| `Mod+W` | Close the active panel tab |
| `Mod+Shift+T` | Reopen the last closed panel tab; a browser tab reopens at its last address |

## App

| Shortcut | Command |
| --- | --- |
| `Mod+K` / `Mod+Shift+P` | Command palette |
| `Mod+O` | Add a project |
| `Mod+,` | Settings |
| `Mod+M` | Minimize the window |
| `Cmd+H` | Hide Kiln (macOS) |
| `Mod+Q` | Quit Kiln |

## Choices and conflicts

- `Mod+N` starts a thread beside the shown one, and `Mod+T` opens a browser tab.
  Reopening a closed tab is `Mod+Shift+T`.
- `Mod+W` closes only panel tabs. With no panel tab open it does nothing, so it
  never closes the window by accident.
- `Mod+Shift+G` steps back through find matches, as in other Mac apps, so
  switching the branch is `Mod+Shift+B`.
- Existing worktrees are listed in the checkout menu (`Mod+Shift+X`); there is
  no separate shortcut for reusing the previous one.

Shortcuts other than plain `Mod` and a letter use `Mod` with `Shift`, `Alt`, a
digit, or a bracket, so they don't clash with editing in text fields. None of
them is a reserved macOS system shortcut.
