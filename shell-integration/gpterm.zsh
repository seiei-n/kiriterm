# gpterm shell integration for zsh
#
# Emits iTerm2-compatible shell integration sequences:
#   OSC 133;A / C / D   prompt and command marks (FinalTerm / iTerm2)
#   OSC 1337;CurrentDir working directory tracking
#   OSC 1337;ShellIntegrationVersion  capability advertisement

if [[ -o interactive ]]; then
  typeset -g __gpterm_cmd_started=0

  __gpterm_precmd() {
    local ret=$?
    if (( __gpterm_cmd_started )); then
      printf '\e]133;D;%s\a' "$ret"
      __gpterm_cmd_started=0
    fi
    printf '\e]1337;CurrentDir=%s\a' "$PWD"
    printf '\e]133;A\a'
  }

  __gpterm_preexec() {
    printf '\e]133;C\a'
    __gpterm_cmd_started=1
  }

  autoload -Uz add-zsh-hook 2>/dev/null
  add-zsh-hook precmd __gpterm_precmd 2>/dev/null || precmd_functions+=(__gpterm_precmd)
  add-zsh-hook preexec __gpterm_preexec 2>/dev/null || preexec_functions+=(__gpterm_preexec)

  printf '\e]1337;ShellIntegrationVersion=1;shell=zsh\a'
fi
