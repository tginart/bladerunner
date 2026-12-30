# SSH sessions

On Home or in a chat, type `/ssh` and press Enter. Use ↑ and ↓ to choose
an action, then press Enter. Esc goes back. Ctrl+C closes the menu.

- **New remote chat** opens a new tab on a trusted host.
- **Continue this chat** copies your saved conversation and tool output.
  Select an SSH alias or type `me@server`. Enter the remote folder without
  quotes, even if it contains spaces. Leave it blank for the login folder.
  Check the destination before you choose **Copy & connect**.
- **Resume a chat** lists recent sessions. Select a title to see its folder
  and session ID, then press Enter to reconnect.
- **Check a host** verifies SSH access and offers setup if needed.
  **Sign in** starts device login on that host.

For a new or continued chat, press Tab in **Folder** to browse the host.
**Table** shows folder names, Git repositories, links, and access.
**Finder** adds shortcuts to your home, the root, and parent folders.
Click either view or press Tab to switch. Type to filter the list. Start
with a dot to see hidden folders. Use ↑ and ↓ to select, → to open,
and ← to go up. Click a row to select it or its right arrow to open it.

Press Enter to put the selection in **Folder**, or Esc to keep the original
path. Choose **This folder** to use the open directory. The browser reads
folder names and metadata over SSH. It sends no chat data. Review the host
and path before you choose **Connect** or **Copy & connect**.

In a remote tab, open `/ssh` to return with the chat, detach, or start a
new local or remote chat. You can also type complete commands directly.
Press Space or Tab after `/ssh` to see named hosts from
`~/.ssh/config` and its `Include` files. Type to filter, use the arrow keys
to select a host, then press Tab to fill it in or Enter to connect. Host
suggestions also appear after commands such as `/ssh portal ` and `/ssh check `.
Use `/ssh help` for command help. The remote status line shows the host.
The examples below use the alias `dev`.

## First connection

1. Verify that `ssh -o BatchMode=yes dev hostname` works in your terminal.
   Then run `/ssh check dev` inside Bladerunner to check the remote installation.
2. Run `/ssh login dev` if you need to sign in on the host. Follow the device
   code instructions in your browser. Your local sign-in stays local.
3. Run `/ssh dev ~/project` to start a new chat. The directory must already
   exist. Quote paths with spaces or omit the path to use the login directory.

If Bladerunner is missing or lacks SSH v3 support, click **Install & retry**
or **Update & retry**. Enter accepts the action. Esc cancels before setup.
Bladerunner verifies the backend and repeats the original command, including
the folder or session ID. You can also run `/ssh install dev` separately.

On a matching OS and CPU, Bladerunner copies the local executable over SSH.
On a different platform, the host uses the [release installer](../install.sh)
and needs access to a compatible release. Both paths use a separate executable
under `~/.bladerunner/ssh/bladerunner-ssh-v3/`. The host's regular CLI stays
in place and takes precedence once it supports SSH v3.

## Continue a conversation

From a saved local chat, run `/ssh portal dev ~/project`. The terminal UI,
current tab, and scrollback stay on your computer. When the status line shows
`SSH dev`, the headless agent on `dev` handles prompts and commands. Run
`!hostname` to check which machine runs them. Use `/ssh local` to move the
conversation back to the original local folder in the same tab.

### Model access

Before a portal sends your chat, Bladerunner checks the host's configuration
for the saved model. This check sends the model ID. It does not send a key
or make a test request to the provider.

- If the host already has a credential, the portal uses it.
- If the host needs a key and your active key is saved for that provider,
  review the host and model. Only on a trusted host, click **Copy key via SCP**
  or press Shift+C to save that provider key there for future chats. The copy
  requires `scp` and host file transfer access. It leaves other logins intact.
- For Palantir AIP, both profiles must name the same Foundry before you
  can copy a saved personal token. Otherwise, use
  `bladerunner login --palantir-aip` on the host.
- For Codex, choose **Sign in** to start device login on the host. Follow
  the browser instructions, then choose **Recheck** to continue the portal.
- You can also set up a key on the host with `/providers` and press Enter to
  **Recheck**. Bladerunner never copies OAuth sessions, environment variables,
  custom endpoint credentials, or a complete login file.
- If an older host or an unknown model prevents the check, **Continue**
  sends only the conversation. Check the host with `/model` before you continue.

Esc cancels at a credential prompt. Retrying a failed copy requires a new
approval if the key is still missing.

### Transfer and recovery

Bladerunner prepares a private snapshot and copies it in the background over
a separate SSH channel. The popup shows the transfer size and progress.
Press Esc to hide the popup and keep the copy going. Stay in the same tab
until the destination opens the session. If the copy fails, you can keep
working in the original session. Device login opens a remote terminal.

If the connection fails, the popup shows the host and the error. Choose
**Retry** to repeat the request or Esc to close it. If the chat was saved
but could not open, **Open copy** reopens it without another transfer.

If the provider rejects encrypted history from the previous session,
Bladerunner retries once without the model-specific history in that request.
The saved chat stays intact. If a prompt still fails after the tab connects,
check the host's models with `/model`.
The remote agent uses the host's settings and sign-in. Its default log is
`~/.bladerunner/logs/unified.jsonl` on the host.

Long conversations can exceed 64 MiB. Both computers need temporary disk
space for the snapshot, and the destination needs space for the new session.
Each individual message or transcript record can use up to 256 MiB.

Each transfer creates an independent session with a new ID. It copies the
visible conversation and model context, which can include sensitive prompts
and tool output. The snapshot excludes credentials. It leaves your checkout,
unsaved edits, permissions and running processes on their original machines.
Sync project files separately.
Wait for the current turn, queued prompts and Changes review questions to finish.
To stop a review question, press Ctrl+C in the review chat before you portal.
A portal starts outside Plan mode. Run `/plan`
on the destination to enter it again.

For a fresh chat, use `/ssh new local` from either machine or `/ssh new dev`
from the local machine. Use `/new` to start another chat on the connected host.

File suggestions with `@`, file previews, Files, Desktop, `/pr`, `/fork`,
`/n-shot`, the Hub browser, `/agents`, `/personas`,
and Remember notes (`#` or `/remember`) need a local session. Run `/ssh local`
first. In an SSH session, use `!ls` to inspect remote files and `/hub list` or
`/hub post` to work with hubs on the remote host.

## Leave a server running

1. In the remote chat, ask Bladerunner to start the server in the background,
   or press **Ctrl+B** while a foreground command runs.
2. Run `/ssh detach`. Your local tab displays the command to reconnect.
3. Run `/ssh resume dev` and choose the chat to reopen it in its saved
   remote folder. Use `/ssh resume dev ID` if you already know the session ID.

On resume, Bladerunner waits for the remote session to confirm Ask mode.
This resets Auto or always-approve for that session.

Remote sessions use the same background leader as assistants. It keeps active
work alive across SSH disconnects. Approvals wait for you to reconnect.
The leader must be available on the host. Sessions with an OS sandbox profile
cannot use this mode. A host reboot, a leader shutdown or a host policy that
ends user processes at logout can stop a server.
