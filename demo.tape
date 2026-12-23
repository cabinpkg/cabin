# VHS tape (https://github.com/charmbracelet/vhs) for the website's
# demo.gif. Record it through `cargo demo-record`, which supplies the
# fresh session and checks it; the typed commands must match the
# xtask-demo `COMMANDS` list.

Output demo.gif
Output demo.txt

Require zsh
Require cabin
Require bat

Set Shell "zsh"
# Lowercase: "TokyoNight" is a separate theme with a dim foreground.
Set Theme "tokyonight"
Set FontSize 34
Set LetterSpacing 0
Set FontFamily "FiraCode Nerd Font,Menlo,monospace"
Set Width 1600
Set Height 900
Set Padding 24
Set TypingSpeed 45ms
# Each Wait below returns once the prompt is back, or fails the
# recording after the timeout.
Set WaitPattern /❯\s*$/
Set WaitTimeout 2m

Hide
Type 'source "$DEMO_RC" && clear' Enter Wait
Show

Type "cabin version" Sleep 350ms Enter Wait Sleep 1s
Type "cd workspace-basic" Sleep 350ms Enter Wait Sleep 700ms

# VHS starts demo.txt at the terminal's first line. Clear before each
# screenful so the output checked by cargo demo-record never scrolls.
Ctrl+L Sleep 300ms
Type "bat --paging=never packages/cli/cabin.toml" Sleep 350ms Enter Wait Sleep 3s

Ctrl+L Sleep 300ms
Type "bat --paging=never packages/cli/src/main.cc" Sleep 350ms Enter Wait Sleep 2500ms

Ctrl+L Sleep 300ms
Type "cabin run -p cli" Sleep 350ms Enter Wait Sleep 1500ms
Type "cabin tree -p cli" Sleep 350ms Enter Wait Sleep 2500ms
