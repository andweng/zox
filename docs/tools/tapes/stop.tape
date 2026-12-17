# The Concepts clip: Ctrl+C during a run. zox shows that it is stopping, the running tasks wind
# down, and the end table still prints. capture.py runs this in a copy of the showcase demo.
Output stop.webm
Output stop.mp4
# Every frame as text, for capture.py's leak check; not published.
Output stop.txt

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
Type "export PS1='$ '; zox run test; clear"
Enter
Wait@600s /^\$$/
Show

Type "zox run test"
Sleep 500ms
Enter
Wait+Screen@60s /test_mean PASSED/
Ctrl+C
# The prompt comes back only after the end table. (Wait+Screen reads the top of the buffer, which
# no longer holds the end table once the output has scrolled.)
Wait@60s /^\$$/
Screenshot stop.png
Sleep 3s
