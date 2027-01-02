# Sashlight

[![CI](https://github.com/davidhfrankelcodes/sashlight/actions/workflows/ci.yml/badge.svg)](https://github.com/davidhfrankelcodes/sashlight/actions/workflows/ci.yml)

A Linux terminal emulator that works like Windows Terminal: a layered
`settings.json`, a settings tab that edits it, profiles, tabs, panes and a
command palette. Written in Rust. Independent, and not affiliated with Microsoft.

![Tabs and split panes](docs/panes.png)

![The settings tab](docs/settings.png)

## Install

Download the archive for your machine from
[Releases](https://github.com/davidhfrankelcodes/sashlight/releases) and unpack it over `~/.local`:

    tar xzf sashlight-*-linux-*.tar.gz --strip-components=1 -C ~/.local

Release builds need glibc 2.39 or newer. On X11 (Xfce, for example) you also need `libxkbcommon-x11`,
which Debian and Ubuntu call `libxkbcommon-x11-0`. To build it yourself with a current stable Rust:

    ./install.sh      # builds, then installs to ~/.local

### In WSL

It runs in WSL 2 with WSLg, which shows Linux windows on Windows, and is installed like on any other Linux. Small
distributions come without the graphics libraries, and then `sashlight` says which ones to install. On Fedora:

    sudo dnf install libglvnd-egl mesa-libEGL mesa-dri-drivers libwayland-egl

Tested on Ubuntu 26.04 and Fedora 45.

## Settings

`~/.config/sashlight/settings.json` is created on first run with a profile for each
shell found in `/etc/shells`. It uses Windows Terminal's names and structure, so
schemes, actions and most profile settings can be pasted across. Comments are fine,
and the settings tab keeps them when it saves. Changes apply when the file is saved.
Names that settings had in earlier versions still work, and saving from the settings tab updates them.

- `ctrl+,` opens the settings tab
- `ctrl+shift+,` opens `settings.json`
- `ctrl+alt+,` opens the built-in defaults, which list every key binding

Values are looked up in the profile, then `profiles.defaults`, then the built-ins.

## Keys to know

| Keys | |
|---|---|
| `ctrl+shift+p` | Command palette (delete the `>` for a command line) |
| `ctrl+shift+t`, `ctrl+shift+1`..`9` | New tab, new tab with a given profile |
| `ctrl+shift+space` | New tab menu. Hold alt for a pane, shift for a window |
| `alt+shift+plus`, `alt+shift+minus` | Split right, split down |
| `alt+arrows`, `alt+shift+arrows` | Move between panes, resize them |
| `ctrl+shift+w` | Close pane |
| `ctrl+shift+f`, `ctrl+shift+m` | Find, mark mode |
| `ctrl+c`, `ctrl+shift+c`, `ctrl+shift+v` | Copy (`ctrl+c` only with a selection), paste |

`ctrl+v` is left to programs, since vim and shells use it. To paste with it as Windows
Terminal does, add `{ "keys": "ctrl+v", "id": "Terminal.PasteFromClipboard" }` to `keybindings`.

Drop files, links or text on a pane to type them there. Files arrive by their names, quoted for a shell, with
`dragDropDelimiter` between them, which is a space unless a profile says otherwise. On X11 and macOS, only files can be dropped.

## Snippets

Snippets are commands you keep to run again: every `sendInput` action in your settings. Save one by
selecting text and choosing "Save as snippet" from its menu, or from a shell:

    sashlight x-save -n "Disk use" -k ctrl+alt+d -- du -sh .

One saved that way is typed but not run.

"Open snippets pane" in the command palette lists them beside your terminal, and "Run snippet..." in a
menu. Neither has a key binding until you give it one. A snippet that ends in ↵ runs at once. The others
are only typed, so you can finish them. In `settings.json`, `\r` is the enter key:

```json
"actions": [
    { "name": "Git", "commands": [
        { "name": "Status", "command": { "action": "sendInput", "input": "git status\r" } },
        { "name": "Commit", "command": { "action": "sendInput", "input": "git commit -m " } } ] }
]
```

A project can bring its own in a `.wt.json`, as in Windows Terminal. They are listed while you are in its folder or below:

```json
{ "snippets": [ { "name": "Build", "input": "make\r", "description": "Build everything" } ] }
```

## Moving tabs between windows

Drag a tab onto another Sashlight window, or drop it anywhere else to give it a window of its own.
Its programs keep running, and its panes and scrollback come along. "Move tab to new window" in the
tab's menu does the same, as does the `moveTab` action with a `window`: `"new"`, a name or an id.

Both windows have to run the same version of Sashlight. The settings tab can't be moved.

## Picking up where you left off

`"firstWindowPreference"` (*When Sashlight starts* in the settings) decides what Sashlight opens when none of its windows are open:

- `"defaultProfile"`: a new tab. This is the default.
- `"persistedWindowLayout"`: the windows from last time, with their tabs and panes in the same directories.
- `"persistedLayoutAndContent"`: the same, with the text they showed. Programs are started afresh below it.

The text is saved when the window closes, and about once a minute while it changes in case it never
gets to. It is kept in `~/.local/state/sashlight/`, unencrypted but readable only by you, up to
10,000 lines of history per pane. Choosing another option deletes it.

The windows from last time are the last one you closed, any closed within ten seconds before it (so
logging out keeps them all), and any that were killed.

On Hyprland with a Lua config, the window you open stays where you opened it, and the others go back
to the workspaces they were on. A workspace that isn't there anymore is made again on the monitor it
was on, whichever port that is plugged into now. Elsewhere, your compositor decides where they appear.

## Command line

Same shape as `wt`:

    sashlight -w 0 new-tab -p Bash -d ~/src \; split-pane -V -s 0.3 htop

`sashlight --help` has the full list.

## As the default terminal

Many desktops and launchers start programs that need a terminal with
[xdg-terminal-exec](https://github.com/Vladimir-csp/xdg-terminal-exec). To have it use Sashlight, put
this on the first line of `~/.config/xdg-terminals.list`:

    sashlight.desktop

In Xfce, choose Sashlight under Settings → Default Applications → Utilities. In Cinnamon, it's System
Settings → Preferred Applications → Terminal.

Started without arguments in a folder other than your home, as file managers do, it opens a tab in that
folder, unless your default profile has a `startingDirectory` other than `~`.

Others have a setting for it, or use `$TERMINAL`. What they need is `-e`, as in most terminals:

    sashlight --title Monitor -e htop -d 5

That opens a window for this command alone, which closes when it ends (`--hold` keeps it open). These
windows aren't restored later, and new tabs don't go there. `--app-id` sets what window rules see.

## macOS

Sashlight also runs on macOS, but this is new. To build the app, run this in a copy of this
repository on a Mac, and move `Sashlight.app` to your Applications folder:

    macos/bundle.sh .

For the command line options, link the program inside it to a folder in your `PATH`:

    ln -s /Applications/Sashlight.app/Contents/MacOS/sashlight /usr/local/bin/sashlight

The usual shortcuts work next to the ones from
Windows Terminal, such as Cmd+C, Cmd+V, Cmd+T, Cmd+W and Cmd+comma. In `settings.json`, write Cmd
as `win` or `cmd`.

The left Option key works as Alt, for shortcuts such as Alt+B in a shell, and the right one types
characters such as € or ñ, like AltGr elsewhere. If your keyboard layout needs Option for symbols such as
@ or [, both type characters. To choose yourself, set `macOptionAsAlt` to `left`, `right`, `both` or
`none`. Key bindings with Alt work with either key.

## Summoning a window

`sashlight --summon` brings the window you used last to the front, on the workspace and monitor
you're on. If it has the focus already, it puts it away. Bind it to a key in your desktop's settings.
In Hyprland's `hyprland.lua`:

```lua
hl.bind("SUPER + grave", hl.dsp.exec_cmd("sashlight --summon"))
```

It takes what `globalSummon` does in Windows Terminal:

| Option | `globalSummon` | |
| --- | --- | --- |
| `-w <name>` | `name` | One window by its name or number. It opens if it isn't there |
| `--desktop <which>` | `desktop` | `any` goes to the workspace the window is on, `toCurrent` (the default) brings it to yours, and `onCurrent` only looks for one on yours, or else opens one |
| `--monitor <which>` | `monitor` | `toMouse` (the default), `toCurrent` for the one with the focus, or `any` to leave it where it is |
| `--no-toggle` | `toggleVisibility: false` | Never put the window away |

As an action in `settings.json`, `globalSummon` works from the command palette and with keys. On Linux
those keys only work inside Sashlight, so have your desktop run `sashlight --summon` for the rest. On
macOS they work everywhere as long as Sashlight runs:

```json
{ "command": { "action": "globalSummon", "name": "work" }, "keys": "ctrl+alt+w" }
```

`dropdownDuration` only does something on macOS; elsewhere windows don't slide in. On Hyprland, a window that is put away goes
to the hidden workspace that the tray icon also uses. On Wayland desktops other than Hyprland, windows
can't be moved between workspaces or monitors, so your desktop decides whether to go to the window or
to fetch it. Tested on Hyprland, GNOME, KDE Plasma, Xfce, Cinnamon and macOS.

## Quake mode

`sashlight --quake` drops a terminal down over the top half of the screen you're on, and hides it
again the next time. Bind it to a key in your desktop's settings. In Hyprland's `hyprland.lua`:

```lua
hl.bind("SUPER + F12", hl.dsp.exec_cmd("sashlight --quake"))
```

It is a window named `_quake`, so `sashlight -w _quake nt htop` opens a tab in it. New tabs only go
there when you ask by name. Set `autoHideWindow` to hide it when it loses focus.

In GNOME, add it under Settings → Keyboard → View and Customize Shortcuts → Custom Shortcuts. In KDE
Plasma, it's System Settings → Keyboard → Shortcuts → Add New → Command or Script. In Xfce, it's
Settings → Keyboard → Application Shortcuts, and in Cinnamon System Settings → Keyboard → Shortcuts →
Custom Shortcuts.

On macOS, give the `quakeMode` action a key in `settings.json`. It works in every app as long as
Sashlight runs:

```json
{ "command": "quakeMode", "keys": "cmd+f12" }
```

If another app fills the screen, macOS goes to the desktop next to it to show the window.

Hyprland needs its Lua config for this. On other Wayland desktops this one window goes through
XWayland, which lets it place itself, and it always opens on the first monitor. Tested on
GNOME 51, KDE Plasma 6, Xfce 4.20 and Cinnamon 6.8.

## Tray icon

Set `alwaysShowNotificationIcon` for an icon in the tray, one for all windows. Clicking it goes to the
window you used last, and its menu lists them all. Your desktop needs a tray that supports
StatusNotifierItem, as most do; GNOME needs an extension.

With `minimizeToNotificationArea`, minimizing a window hides it until you choose it from the icon.
Hiding needs Hyprland with a Lua config. Tiling compositors don't show the minimize button unless you
set `windowButtons` to `always`. On other desktops windows are minimized as usual. In GNOME, clicking
the icon opens its menu.

On macOS the icon is in the menu bar, and clicking it opens the menu. Hiding minimized windows works
there too. A click on the icon in the Dock also brings back the last one, if no other window is open.

## Claude Code and other agents

Programs can tell a terminal what they are doing with the
[Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status) (OSC 7501), and
Claude Code 2.1.295 or later does so by itself. Its tab then shows whether it is working, needs you, is
done or has failed, and pointing at the tab says more. While you are in another tab or window, you also
get a notification when it needs you or has finished, and clicking it leads to that tab. macOS asks once
whether Sashlight may show them. Set `programStatusNotifications` to `false` to go without.

Shift+Enter starts a new line there without any setup. When the clipboard holds a picture, the keys for
pasting let the agent fetch it. That can't work over SSH, where it would look at the clipboard of the
other computer.

## Pixel shaders

A profile can have a shader that draws over everything in its panes. Those for Windows Terminal work
as they are, such as [its samples](https://github.com/microsoft/terminal/tree/main/samples/PixelShaders):

```json
"experimental.pixelShaderPath": "~/shaders/Retro.hlsl",
"experimental.pixelShaderImagePath": "~/shaders/image.png"
```

So do GLSL shaders with a `mainImage`, as on Shadertoy and in Ghostty. The text is `iChannel0`.

As in Windows Terminal, a shader only sees what is behind the text as transparent if `opacity` is below
100 or there is a background image. After changing a shader, toggle the visual effects from the command
palette twice to load it again. Shaders that use the time are drawn all the time, which takes power.
They need OpenGL 3.3.

## Extensions

Programs can add profiles, color schemes and commands, and change profiles, with the same
[JSON fragments](https://learn.microsoft.com/windows/terminal/json-fragment-extensions) as in Windows
Terminal. They go in a folder with the program's name, for one user or for everyone:

    ~/.local/share/sashlight/fragments/{app-name}/{file-name}.json
    /usr/share/sashlight/fragments/{app-name}/{file-name}.json

```json
{
    "profiles": [
        { "name": "Database", "commandline": "psql", "icon": "database.svg" },
        { "updates": "{guid of a profile}", "colorScheme": "Campbell" }
    ]
}
```

Icons and background images can be in the same folder. Your own settings always win, and extensions
can't bind keys. The Extensions page of the settings lists what each one does, and turns it off. New
ones show up in the next window you open; a profile you delete stays deleted.

## Shell integration

Prompt marks, "select command output", pass/fail ticks on the scrollbar and suggestions from
your earlier commands need the shell to say where prompts are (OSC 133). For bash, at the end of `~/.bashrc`
(Bash 5.1 or newer):

```bash
if [ "$TERM_PROGRAM" = sashlight ]; then
  __sashlight_prompt() { local e=$?; printf '\e]133;D;%s\a\e]7;file://%s%s\a' "$e" "$HOSTNAME" "$PWD"; return $e; }
  __sashlight_mark() { [[ $PS1 == *'133;A'* ]] || PS1='\[\e]133;A\a\]'$PS1'\[\e]133;B\a\]'; }
  PROMPT_COMMAND=(__sashlight_prompt "${PROMPT_COMMAND[@]}" __sashlight_mark)
  PS0='\e]133;C\a'$PS0
fi
```

For zsh, at the end of `~/.zshrc`:

```zsh
if [ "$TERM_PROGRAM" = sashlight ]; then
  __sashlight_precmd() { printf '\e]133;D;%s\a\e]7;file://%s%s\a' "$?" "$HOST" "$PWD" }
  __sashlight_preexec() { printf '\e]133;C\a' }
  precmd_functions=(__sashlight_precmd $precmd_functions)
  preexec_functions+=(__sashlight_preexec)
  PS1=$'%{\e]133;A\a%}'$PS1$'%{\e]133;B\a%}'
fi
```

With that, <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>.</kbd> (<kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>.</kbd> on macOS)
lists the commands you ran in this pane and your snippets, filtered by what you have typed so far.
The one you pick replaces that, and waits for you to press Enter. Commands of several lines aren't listed.

In Bash this also works with prompts that are rebuilt every time, such as Starship's, as long as it
comes after them. Without it, Sashlight marks the lines where you press Enter.

## Images

Programs can show images in the terminal as sixels. With ImageMagick, for example:

    magick photo.jpg -resize 800x sixel:-

Images scroll with the text and grow and shrink with the font. They move along with a tab, but they
aren't saved: when a window comes back with its text, there is empty space where they were.

## Not the same as Windows Terminal

Different on Linux: blur behind a translucent window comes from your compositor;
Wayland doesn't let a window place itself or, outside of the compositor's own menus, stay on top; each window is its own process.

## Development

    cargo run
    cargo test                                   # includes headless UI tests
    SASHLIGHT_SHOTS=/some/dir cargo test ui_tests # also saves a screenshot from each
    cargo build && tests/desktop/run.sh gnome    # use it on a real desktop, in a Docker container

The UI tests render through Vulkan. Without a GPU, install a software driver
(`mesa-vulkan-drivers` on Ubuntu, `vulkan-swrast` on Arch). CI runs `cargo fmt --check`,
`cargo clippy` with warnings as errors, the tests, and `cargo deny` on every pull request.

To release, set `version` in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, commit,
then push a matching tag such as `v0.5.3`. GitHub Actions tests, builds and publishes it.

## License

[MIT](LICENSE). The built-in settings and color schemes are partly from
[Windows Terminal](https://github.com/microsoft/terminal), also MIT ([notice](licenses/windows-terminal.txt)).
Release downloads list the licenses of everything built in, in `share/doc/sashlight/THIRD-PARTY-LICENSES.txt`;
`licenses/collect.py` makes that file.
