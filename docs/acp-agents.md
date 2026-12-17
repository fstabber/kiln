# Local ACP agents

Kiln can run any coding agent that speaks the [Agent Client Protocol](https://agentclientprotocol.com/) (ACP) over stdio, in addition to its built-in providers.

## Add an agent

1. Open **Settings → Providers** and find **Local ACP agents**.
2. Choose **Add agent** and enter:
   - **Display name**: what Kiln calls the agent.
   - **Executable**: a path, or a command name found on your `PATH`.
   - **Arguments**: one per line. Each line is passed exactly as written, with no shell, so quotes, `~` and `$VARIABLES` are not expanded. For example, `dsh` with the arguments `--profile` and `acp`.
3. Turn the agent **On**. New agents start off, and only agents that are on appear in the model picker.

Kiln checks each agent when you open the page. The check starts the command, asks it to initialize, then stops it, without opening a session. The result shows what the agent reports about itself: its name and version, whether it can continue earlier sessions, whether it accepts images or documents, and whether it asks you to sign in.

You can add as many agents as you like. Editing or removing one doesn't affect agents running in threads. A thread whose agent was removed or turned off shows it in the model picker and can switch to another provider.

## What Kiln uses from the agent

- **Models.** Models come from the agent's session. Before a thread's first turn, the picker shows **Agent default** plus the models the agent listed in your most recent thread with it.
- **Options.** Once a session reports them, the agent's other settings appear in the model picker. Its reasoning level is listed like other providers' and shown after the model's name in the composer. Its mode and any other options sit below as rows: a select opens its values, and an on/off option switches in place. A choice applies from the next turn. If the agent refuses one, the thread says so and the turn continues with the agent's own setting.
- **Commands.** The agent's slash commands appear in the `/` menu once a session starts.
- **Sessions.** When the agent can resume or reload a session, the thread continues it. Otherwise each turn starts a new session that receives a recap of the conversation.
- **Questions.** Questions the agent asks through forms appear in the composer.
- **Stopping.** Stopping a turn asks the agent to cancel through ACP, and then ends the process.

Kiln doesn't compact an ACP agent's context or change its goal, and follow-ups wait until the current turn ends.

## Permissions

Kiln doesn't sandbox ACP agents. An agent runs with your user's access, and Kiln sees only the permission requests the agent chooses to send.

- **Manual** shows each request. Your Manual rules and standing approvals apply, and anything a rule blocks is refused without asking.
- **Full access** allows every request, except what a Manual rule blocks.

Kiln always answers with a one-time choice, never with the agent's "always allow" options. Kiln offers the agent no file system or terminal access of its own.

## Privacy

Kiln starts only the command you entered. It doesn't search a registry, download or update agents, or contact any service for them. Sign-in and credentials stay with the agent; sign in with the agent's own tools if it asks. The agent and its model provider process your prompts and the context it reads under their own terms.

Local ACP agents run only on the computer where they're configured. Kiln Server doesn't run them.
