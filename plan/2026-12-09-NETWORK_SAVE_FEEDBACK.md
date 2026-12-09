# Acknowledge saved gateway network settings

- [x] Inspect the production listener and the settings form lifecycle.
- [x] Show a saved confirmation and show Save & Restart when network settings change. Preserve edits in other settings and prevent network edits while saving.
- [x] Review the implementation and cover disabling HTTPS followed by another save in the browser.
- [x] Review failure handling and run the desktop and website validation.
- [x] Sign, commit, and push the validated changes.

The form shows a saved confirmation after the settings command and reload
finish. New listener edits reveal Save & Restart again. Gateway startup
errors continue to appear in Server Status, and network saves preserve draft
request limits.

The browser check disabled HTTPS, verified the saved confirmation, and saved
a later port change. A simulated save failure preserved the draft and allowed
retry. All 161 frontend tests, the desktop frontend build, and the website
build check passed.
