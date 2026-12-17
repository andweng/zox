# The home page clip: lint and a three-version test matrix run in parallel, one test task fails,
# its output shows, and the end table follows. capture.py runs this in a copy of the showcase demo.
Output home.webm
Output home.mp4
# Every frame as text, for capture.py's leak check; not published.
Output home.txt
Output home.gif

Set Shell bash
Set FontFamily "DejaVu Sans Mono"
Set FontSize 18
Set Width 1200
Set Height 680
Set Padding 24
Set Theme "Catppuccin Mocha"
Set TypingSpeed 60ms

# Build the environments first, off camera, so the recording shows a warm run.
Hide
Type "export PS1='$ '; zox run lint test; clear"
Enter
Wait@600s /^\$$/
Show

Type "zox run lint test"
Sleep 500ms
Enter
# The prompt comes back only after the end table. (Wait+Screen reads the top of the buffer, which
# no longer holds the end table once the output has scrolled.)
Wait@60s /^\$$/
Screenshot home.png
Sleep 3s
