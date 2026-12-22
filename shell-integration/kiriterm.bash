# KiriTerm shell integration for bash
#
# Add this line to ~/.bashrc (or ~/.bash_profile):
#   source ~/.config/kiriterm/shell-integration/kiriterm.bash

if [[ $- == *i* ]]; then
  __kiriterm_cmd_started=0
  __kiriterm_in_prompt=0

  __kiriterm_precmd() {
    local ret=$?
    __kiriterm_in_prompt=1
    if [[ $__kiriterm_cmd_started == 1 ]]; then
      printf '\e]133;D;%s\a' "$ret"
      __kiriterm_cmd_started=0
    fi
    printf '\e]1337;CurrentDir=%s\a' "$PWD"
    printf '\e]133;A\a'
    __kiriterm_in_prompt=0
  }

  __kiriterm_preexec() {
    if [[ $__kiriterm_in_prompt == 0 && $__kiriterm_cmd_started == 0 ]]; then
      printf '\e]133;C\a'
      __kiriterm_cmd_started=1
    fi
  }

  trap '__kiriterm_preexec' DEBUG
  PROMPT_COMMAND="__kiriterm_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
  printf '\e]1337;ShellIntegrationVersion=1;shell=bash\a'
fi
