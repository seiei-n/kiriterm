# KiriTerm shell integration for fish
#
# Add this line to ~/.config/fish/config.fish:
#   source ~/.config/kiriterm/shell-integration/kiriterm.fish

function __kiriterm_preexec --on-event fish_preexec
    printf '\e]133;C\a'
end

function __kiriterm_postexec --on-event fish_postexec
    printf '\e]133;D;%s\a' $status
end

function __kiriterm_prompt --on-event fish_prompt
    printf '\e]1337;CurrentDir=%s\a' $PWD
    printf '\e]133;A\a'
end

printf '\e]1337;ShellIntegrationVersion=1;shell=fish\a'
