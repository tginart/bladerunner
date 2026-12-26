# Blade Runner Desktop

Type `/desktop` in a fullscreen session. The desktop opens on the session’s working folder. Click the corner avatar to chat with that same agent. **New Agent** opens a separate Blade Runner conversation in its own terminal window.

## Working with files and apps

Move the pointer to the bottom edge to reveal the centered dock. **Terminal** opens a shell in the folder shown on the desktop. You can start tmux, Codex, Claude Code, an editor, or any installed command there. Click a pin to open its app or raise its existing window. If several instances are running, choose one from the list. Shift-click the pin to launch another instance. The initial dock includes Files, Terminal, New Agent, Settings, and one supported system monitor if installed.

Click anywhere on a desktop tile to select it. Double-click the tile for a folder to browse it or click the path to enter a location. In a **Files** window, **Show on desktop** changes the background folder. Open windows keep their working directories. Double-click an executable to run it or another regular file to preview it. Drag a file to the avatar or chat rail to add its path to your draft. The standalone file browser is also available as `bladerunner desktop files [path]`.

Double-click a video on the desktop background or select it and press Enter to play it in the terminal. Press Esc to return to the desktop. Videos opened in a Files window use the default macOS app when available and fall back to terminal playback. See [video playback](../README.md#video-playback) for setup and controls.

Hold the title bar to move a window, a side to resize one dimension, or the striped lower-right grip to resize both. The window follows the pointer cell by cell. During a resize the frame shows the content size in columns × rows, and the running terminal app receives its new dimensions. Release the button to finish. If a release is lost, Esc ends the gesture at its current position.

Drag the left edge of the session chat to change its width. Drag its title into the desktop to float it, then click **Dock ⇥** to return it to the side. The title-bar buttons minimize, maximize, and close. Moving the pointer to the top of a maximized window reveals its controls. Terminal apps receive ordinary keys, mouse events, and paste in their own coordinates. Shift-drag across terminal text, then drag the selection to chat to add it to the draft.

## Keyboard controls

Press **Ctrl+Option+Arrow** on macOS or **Ctrl+Alt+Arrow** elsewhere to snap the focused window to the left, right, top, or bottom half. To change the shortcut, open **Settings → Snap** and press Enter to cycle through Ctrl+Alt, Ctrl+Shift, Alt+Shift, and prefix only. If your terminal or another app takes the shortcut, use the prefix followed by an arrow.

Click **−** or press **F12** then **-** with the default prefix to minimize a window. It curves into its highlighted dock entry. Click that entry or select it with Enter to watch the window expand back to its previous size and position. You can type as soon as you restore it.

Press the prefix, then the action key. The default prefix is **F12**. Settings also offers F10 and F9. Press the prefix twice to send it to the focused terminal.

| After the prefix | Action |
| --- | --- |
| Arrow keys | Snap to the corresponding half |
| 7, 9, 1, 3 | Snap to the top-left, top-right, bottom-left, or bottom-right quarter |
| 0 | Return to floating placement |
| m, −, x | Maximize or restore, minimize, close |
| Tab | Focus the next visible window |
| d | Open the dock. Use arrows and Enter to choose an item |
| a | Open the avatar or review a flag |
| t, f, n, s | Open Terminal, Files, New Agent, or Settings |
| y | Add the terminal text selection to your chat draft |
| q or Esc | Return to ordinary chat |

## Working with the agent

Ask “Put the terminal on the left and show the failing tests on the right.” The session agent can read a particular window, change its placement, and draw a clickable results list. Select a row for details. Enter adds it to your chat draft.

Ask for a reusable app and the agent can write a normal project command such as `./bin/test-dashboard`. It can run the command in a window or add a shortcut to the displayed folder. Removing a shortcut leaves the executable in place. Settings lets you search installed command names, add arguments, reorder dock pins, and remove them.

When a minimized app exits unsuccessfully or reports a failed command through shell integration, the avatar shows **!**. Open the flag to ask the session agent to investigate the captured output. A minimized Blade Runner agent can also flag a pending approval. Choosing that item restores its original prompt, where you can approve or decline. With multiple items, the avatar offers a picker.

## Leaving the desktop

Returning to chat keeps apps running. On a full quit, the default setting stops desktop-managed apps and saves their layout. Reopening the session presents stopped windows with a reopen action. Select **Keep apps and reconnect** in Settings to leave apps running after quit. Reopening the session reconnects to the same process or shows its final screen and exit status if it finished while you were away.
