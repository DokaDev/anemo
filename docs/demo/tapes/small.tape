# The still of a wide pane six rows high, as beside other work in tmux: what the overview shows there.
# The same warm Mac as hero.tape's.
Require anemo
Source settings.tape
Set Columns 200
Set Rows 6

Hide
Type "anemo --interval 0.5"
Enter
Wait+Screen /Fan 1/
# The graph over the last minute, and more than a minute to fill it.
Type "ww"
Sleep 80s
Show

Wait+Screen /DEMO/
Sleep 1s
Screenshot small.png
Sleep 500ms
