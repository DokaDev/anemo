# What a daemon changes, on the same warm Mac as hero.tape's: anemo opens without a password, what
# one window sets the other shows, and with both closed the fan stays so. Two windows, one above the
# other, in a tmux with a socket of its own and nobody's settings, whose server render.sh ends. A
# Wait looks at the whole screen, so what both are to show is in its expression twice.
Require anemo
Require tmux
Source settings.tape

Hide
Type@5ms `tmux -L anemo-demo -f /dev/null new -d "PS1='> ' bash --noprofile --norc"`
Enter
Type@5ms `tmux -L anemo-demo set -g status off \; set -as terminal-features ",*:RGB"`
Enter
Type@5ms `tmux -L anemo-demo split-window -v "PS1='> ' bash --noprofile --norc" \; select-pane -t :.0`
Enter
Type@5ms "tmux -L anemo-demo attach"
Enter
# The line between the two.
Wait+Screen /─────/
# Into the second minute, when the Mac is warm and lets one fan be taken at once.
Sleep 76s
Show

Type "anemo"
Enter
Wait+Screen /x max/
Sleep 1s
Ctrl+B
Type "o"
Type "anemo"
Enter
Wait+Screen /x max[\s\S]*x max/
Sleep 1s
# Set below, seen above.
Type "x"
Wait+Screen /→ 5,349[\s\S]*→ 5,349/
Sleep 3s
Type "q"
Sleep 500ms
Ctrl+B
Type "o"
Type "q"
Sleep 1500ms
# Nobody was there, and it is as it was.
Type "anemo"
Enter
Wait+Screen /→ 5,349/
Sleep 3s
