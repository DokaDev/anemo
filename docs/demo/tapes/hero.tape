# The README's recording and the three stills of its pages, on the simulated Mac of the demo
# build. Every Wait checks the screen: a recording that no longer matches anemo fails
# (docs/demo/render.sh). Times matter: the demo's load starts over every minute, a build from
# 10 to 45 s after it begins.
Require anemo
Source settings.tape

Hide
Type "anemo --interval 0.5"
Enter
Wait+Screen /Overview/
Wait+Screen /Fan 1/
# The charts over the last minute, and a minute of the Mac on its own to fill them.
Type "ww"
Wait+Screen /last 1m/
Sleep 60s
Show

Sleep 2s
# Onto its curve, on the curve page.
Type "3"
Wait+Screen /Balanced/
Sleep 1s
Enter
Wait+Screen /taking/
Sleep 800ms
Type "1"
Wait+Screen /taking…/
Sleep 1s

# The Mac takes some seconds to let its fans go: cut.
Hide
Type "3"
Wait+Screen /following/
Type "1"
Wait+Screen /Hottest/
Show

# The build has started: the fans speed up with the heat.
Sleep 6s
Screenshot overview.png
Sleep 500ms
Type "2"
Wait+Screen /Battery/
Sleep 1s
Screenshot sensors.png
Sleep 1500ms
Type "3"
Wait+Screen /following/
Sleep 1s
Screenshot curve.png
Sleep 2s
