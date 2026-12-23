# The demo shell's setup, sourced by demo.tape and `cargo demo-check`.
# Suppress Cabin's build status lines, which include the temporary build paths.
export CABIN_TERM_QUIET=1
export BAT_STYLE=numbers
PROMPT='%B%F{cyan}%~%f%b
%B%(?.%F{green}.%F{red})❯%f%b '

# The tape uses simple commands with an optional path as the last word.
demo_highlight() {
  local command_name=${BUFFER%% *} last=${BUFFER##* }
  region_highlight=("0 ${#command_name} fg=green,bold")
  if [[ -f $last || ( $command_name == cd && -d $last ) ]]; then
    region_highlight+=("$(( ${#BUFFER} - ${#last} )) ${#BUFFER} underline")
  fi
}
zle -N zle-line-pre-redraw demo_highlight

# Each command the shell reads appends `<exit status> <command>` to
# $DEMO_LOG, which those checks compare with the expected session.
demo_preexec() { demo_command=$1 }
demo_precmd() {
  local st=$?
  if [[ -n $demo_command ]]; then
    print -r -- "$st $demo_command" >> "$DEMO_LOG"
  fi
  demo_command=
}
preexec_functions+=(demo_preexec)
precmd_functions+=(demo_precmd)
