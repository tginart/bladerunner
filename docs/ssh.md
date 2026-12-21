# SSH sessions

Use a trusted SSH host such as `me@server` or an alias from `~/.ssh/config`.
On Home or in a chat, type `/ssh` and press Space to see named hosts from
`~/.ssh/config` and its `Include` files. Type to filter, use the arrow keys
to select a host, then press Tab to fill it in or Enter to connect. Host
suggestions also appear after commands such as `/ssh portal ` and `/ssh check `.
Use `/ssh help` for command help. The remote status line shows the host.
The examples below use the alias `dev`.

## First connection

1. Run `/ssh check dev` to check the remote installation without changing it.
2. Run `/ssh login dev` if you need to sign in on the host. Follow the device
   code instructions in your browser. Your local sign-in stays local.
3. Run `/ssh dev ~/project` to start a new chat. The directory must already
   exist. Quote paths with spaces or omit the path to use the login directory.

Connections automatically run the [release installer](../install.sh) if
Bladerunner is missing. You can also run `/ssh install dev` separately.
The host needs a POSIX shell and access to the release downloads for installation.
Both machines need a build with SSH support. If the check finds an older
incompatible version, [update it](updates.md) on the host first.

## Continue a conversation

From a saved local chat, run `/ssh portal dev ~/project`. Once the remote chat
opens, you can continue the conversation there. Run `/ssh local` from the
remote chat to return to the local folder where you connected.

Each transfer creates an independent session with a new ID. It copies the
visible conversation and model context, which can include sensitive prompts
and tool output. It leaves your checkout, unsaved edits, credentials, permissions
and running processes on their original machines. Sync project files separately.
Wait for the current turn and queued prompts to finish before transferring.
The transfer limit is 64 MiB.

For a fresh chat, use `/ssh new local` from either machine or `/ssh new dev`
from the local machine. Use `/new` to start another chat on the connected host.

## Leave a server running

1. In the remote chat, ask Bladerunner to start the server in the background,
   or press **Ctrl+B** while a foreground command runs.
2. Run `/ssh detach`. Your local tab displays the command to reconnect.
3. Run `/ssh resume dev ID` to reopen the session in its saved remote folder.
   Use `/ssh list dev` to find recent session IDs after a disconnect.

Remote sessions use the same background leader as assistants. It keeps active
work alive across SSH disconnects. Approvals wait for you to reconnect.
The leader must be available on the host. Sessions with an OS sandbox profile
cannot use this mode. A host reboot, a leader shutdown or a host policy that
ends user processes at logout can stop a server.
