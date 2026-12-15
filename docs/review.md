# Review changes and open a pull request

Open **Changes** from the thread’s panel. Each comparison uses that thread’s
checkout. **Uncommitted** shows the working tree, **Branch** shows the
comparison with a base branch, and **Commits** lets you review recent commits.
**Turn changes** shows captured edits from recent agent turns. Kiln skips
turns it cannot attribute safely, such as simultaneous turns in one checkout
or a history change that makes the starting point ambiguous.

Pick a file to see its diff. Use **Split** for a side-by-side comparison,
**Ignore space** for whitespace-insensitive review, and **Colors** for the
colorblind-friendly palette. **Collapse** starts with the file list and opens
diffs as you choose them. These preferences are saved. The checkmark on a file
collapses its diff as reviewed. Click the diff and press **Cmd+F** or **Ctrl+F**
to search all loaded files. **Enter** and **Shift+Enter** move between matches.

In **Uncommitted**, click **Commit** to review the branch and file count.
Choose **Commit**, **Commit and push**, or **Commit, push and open PR**.
**Draft with agent** fills the editable fields. Confirm the action when
the text and destination are ready. If a push or pull request fails after
the commit, the feedback shows which steps finished and the Git or hosting
tool error. Kiln uses your installed `git`, `gh`, or `glab` and their
existing sign-ins.

A pull request created here is linked to the thread. You can also link an
existing pull request by URL. **Refresh** reads its checks, review state, and
merge status. **Watch** periodically checks for changes and adds updates to
the conversation. **Stop watch** disables that polling. Merged and closed
pull requests stop their watches automatically.

Open **Usage** for the allowance and reset times providers report. If a
subscription limit interrupts a turn, the conversation stays resumable.
Choose another installed provider and model with the composer’s model picker,
then click **Resume** to continue in the same thread. If the original
provider reported a future reset, **Resume** becomes available on that
provider when the window resets.
