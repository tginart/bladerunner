# xai-grok-pager

Terminal UI (TUI) for Grok Build. Provides the interactive full-screen interface
including the scrollback view, prompt input, session management, and all modal
dialogs.

## Architecture

```
src/
├── app/                 # Application state and event handling
│   ├── app_view.rs      # Top-level state (welcome screen, agents, config)
│   ├── agent_view/      # Per-session agent view (struct in mod.rs + per-domain impl modules)
│   ├── dispatch/        # Action → Effect dispatcher (router + per-domain modules)
│   ├── effects.rs       # Async side effects (ACP calls, file I/O)
│   └── event_loop.rs    # Main event loop (input, ticks, ACP messages)
├── views/               # UI components
│   ├── prompt_widget.rs # Text editor with file search, slash, history
│   ├── welcome/         # Welcome screen (logo, menu, prompt)
│   ├── extensions_modal.rs   # Extensions modal (hooks, plugins, marketplace, skills, MCP servers)
│   ├── file_search/     # @-completion dropdown and line viewer
│   ├── slash_dropdown.rs# /command completion dropdown
│   └── ...              # Scrollback, status bar, panes, etc.
├── scrollback/          # Message history rendering
├── slash/               # Slash command registry and built-in commands
├── appearance/          # Theme and pager.toml config
├── acp/                 # Agent Communication Protocol client state
└── render/              # Low-level rendering helpers (color, wrapping, etc.)
```

## Key Concepts

- **AppView** — owns the welcome screen, agent sessions, and global config
- **AgentView** — one per session; owns the prompt, scrollback, tool panes, and modals
- **PromptWidget** — text editor component with file search (`@`), slash commands (`/`), history search, and paste elements
- **Action/Effect** — Elm-style architecture: input → Action → dispatch → Effect → state update

## Keyboard Shortcuts

| Key | Context | Action |
|-----|---------|--------|
| `Ctrl+P` or `?` | Agent screen | Open command palette |
| `Ctrl+L` | Any (non–VS Code family) | Open plugins/hooks modal; on VS Code / Cursor / Windsurf / Zed use `/plugins` or `/hooks` (`Ctrl+L` is mid-turn interject) |
| `Tab` | Prompt | Switch to scrollback |
| `Esc` | Turn running | Cancel — in minimal mode or with vim scrollback mode off (the default). Fullscreen vim mode: no-op (use `Ctrl+C`) |
| `Esc` `Esc` | Idle, non-empty prompt | Clear prompt (within 800ms; first press shows hint) |
| `Esc` `Esc` | Idle, empty prompt + messages | Open rewind picker (silent first press) |
| `Ctrl+M` | Prompt | Toggle multiline mode |
| `Shift+Enter` | Prompt | Insert newline |
| `/` | Prompt | Start slash command |
| `@` | Prompt | Start file search |
| `!` | Prompt (empty) | Enter bash mode |
| `Ctrl+C` | Prompt (with text) | Clear prompt (even while turn running) |
| `Ctrl+C` | Prompt (empty) + turn running | Cancel running turn |
| `Ctrl+B` | Agent screen + foreground command running | Send the command to the background |
| `Ctrl+G` | Agent screen (full TUI) | Toggle the tasks pane |
| `Ctrl+G` | Ordinary composer (minimal mode) | Edit the draft externally; use the command-palette entry if the chord is reserved |

## File browser

In the fullscreen TUI, `/files` opens a file tree and read-only preview in the
conversation area. Click a directory or press Enter to expand it, and click a file
or press Enter to preview it. Arrow keys navigate; Left/Right collapse and expand.
Tab cycles from the tree to the preview to the prompt. Narrow terminals show one
browser pane at a time. The browser starts in the session's working directory.
Click **Hide tree** or press `T` to give the preview the full Files pane.
**Show tree** or `T` brings back the tree with its selection and folders intact.

Hover over **Layout** and click an arrow to place Files above, below, left, or
right of the conversation. Click **Full** in the center to fill the conversation
area again. You can also press `L` to cycle through the layouts.
In a left or right split, drag the vertical divider to give Files 35–65% of
the available width. It starts at 50% and remembers the split for the session.

Use `o` or **Open in Default App** to open the selected file through its OS
association, `r` to refresh, and `.` to include hidden and ignored files. Text
previews have syntax colors, line numbers, search (`/`), selection (`v`), and copy
(`y`). Large previews are truncated; binary and non-UTF-8 files show a notice.

Use **Wrap** (`W`) to fit long source or diff lines to the pane. With wrap off,
pan with the horizontal wheel, Shift+wheel, Left/Right in the preview, or the
bottom scrollbar. For Markdown files, click the eye in the upper right (`M`) to
switch between source and the terminal-rendered document.

Click **Copilot** (`C`) to review pending agent edits inline. Files opens beside
chat when space permits. Additions show `+` and removals show `−`. Click a diff
line to select its hunk or use `[` and `]` to navigate across files. Click
**Keep** or **Reject** beside a change to act on that hunk. Narrow panes show
`✓` and `×`. Use **Keep hunk** or **Reject hunk** in the toolbar for either
decision on the selected hunk. The **Scope** button (`S`) also offers file or
session actions. The `K` and `X` shortcuts use the selected scope. Rejecting a
file or all pending edits asks for confirmation. Use `/changes` to inspect
pending hunks that also include manual edits. Toggle Copilot off to return to
the previous layout. Pending edits remain available when you return.

Press `e` or **Edit** to choose Neovim, Vim, or nano from the programs installed
on your PATH. The editor runs in a child PTY inside the preview pane. Its normal
keys, including Esc and Ctrl+X, go to the editor. `Ctrl+]` returns focus to the
tree. Exit the editor normally to reload the read-only preview. Closing Files
keeps an active editor available when you reopen `/files`; ending the session
stops its editor process. No editor is required to browse or preview files.

## Docs

- [Terminal Support & Troubleshooting](docs/user-guide/21-terminal-support.md) — tmux/SSH truecolor, clipboard, mouse, diagnostics, `/doctor`
- [Hooks & Plugins Guide](docs/hooks-and-plugins.md) — managing hooks, plugins, and marketplace sources
- [Custom Hooks Guide](docs/custom-hooks.md) — creating, configuring, and writing your own hooks
- [Hook Examples](../xai-grok-hooks/examples/README.md) — sample hooks for common workflows
- [Hooks Crate (`xai-grok-hooks`)](../xai-grok-hooks/) — hook runtime, event types, and execution engine
- [Plugin Marketplace Crate (`xai-grok-plugin-marketplace`)](../xai-grok-plugin-marketplace/) — marketplace source loading, scanning, and install
