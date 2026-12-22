# gpterm shell integration for bash
#
# Add this line to ~/.bashrc (or ~/.bash_profile):
#   source ~/.config/gpterm/shell-integration/gpterm.bash

if [[ $- == *i* ]]; then
  __gpterm_cmd_started=0
  __gpterm_in_prompt=0

  __gpterm_precmd() {
    local ret=$?
    __gpterm_in_prompt=1
    if [[ $__gpterm_cmd_started == 1 ]]; then
      printf '\e]133;D;%s\a' "$ret"
      __gpterm_cmd_started=0
    fi
    printf '\e]1337;CurrentDir=%s\a' "$PWD"
    printf '\e]133;A\a'
    __gpterm_in_prompt=0
  }

  __gpterm_preexec() {
    if [[ $__gpterm_in_prompt == 0 && $__gpterm_cmd_started == 0 ]]; then
      printf '\e]133;C\a'
      __gpterm_cmd_started=1
    fi
  }

  trap '__gpterm_preexec' DEBUG
  PROMPT_COMMAND="__gpterm_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
  printf '\e]1337;ShellIntegrationVersion=1;shell=bash\a'
fi
