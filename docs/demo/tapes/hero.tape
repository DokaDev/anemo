# The README's recording and the three stills of its pages, on the simulated Mac of the demo
# build. It is the warm Mac of the README: macOS runs both fans, one is put on its curve and taken
# at once, and the other stays the Mac's. Every Wait checks the screen: a recording that no longer
# matches anemo fails. The daemon is docs/demo/render.sh's, and with it the Mac begins. Times matter:
# the demo's load starts over every minute, a build from 10 to 45 s after that, and the fans are
# shown a build into the second minute, when the Mac is warm (the test
# a_warm_mac_runs_its_fans_and_lets_one_be_taken_at_once).
Require anemo
Source settings.tape

Hide
Type "anemo --interval 0.5"
Enter
Wait+Screen /Overview/
Wait+Screen /Fan 1/
# The daemon has answered: the keys count.
Wait+Screen /x max/
# The charts over the last minute, and more than a minute of the Mac on its own to fill them.
Type "ww"
Wait+Screen /last 1m/
Sleep 80s
Show

# Both fans turning, run by the Mac.
Sleep 3s
# One onto its curve, on the curve page.
Type "3"
Wait+Screen /not following/
Sleep 1200ms
Enter
Wait+Screen /following · at/
Sleep 1s
# It speeds up past the other, which stays the Mac's.
Type "1"
Wait+Screen /Hottest/
Sleep 5s
Screenshot overview.png
Sleep 500ms
Type "2"
Wait+Screen /Sensors · 243/
Sleep 1s
Screenshot sensors.png
Sleep 1500ms
Type "3"
Wait+Screen /following · at/
Sleep 1s
Screenshot curve.png
Sleep 1500ms
