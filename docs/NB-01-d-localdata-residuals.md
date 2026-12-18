# NB-01-d LocalData residual inventory
The original independent account residue-after-uninstall-031-clean.json records localDataFiles=19, but contains no individual file names. The later overlay cycle removed that account's LocalData files. A read-only lookup of the old location could not recover the list. The exact 19 names are therefore pending WorkBuddy's next clean uninstall snapshot.
| Candidate relative path | Source | Purpose / retention |
|---|---|---|
| cards/*.jpg | concat/src/studio/speech.rs:17; concat-host/src/cards.rs | Generated preview cards, safe to regenerate |
| logs/bobbycat-*.log | concat-host/src/logs.rs:26 | Runtime diagnostics; preserve current log, prune old |
| startup/running | concat/src/lib.rs:3723 | Crash detection, keep while process runs |
| titles/ | concat-host/src/titles.rs:213 | Title resources; verify origin before removal |
| sounds/ | concat-host/src/sounds.rs:369 | Sound cache/user assets; keep unless explicitly cleared |
| whisper-models/, tts-models/ | concat-host/src/dirs.rs DATA_FOLDERS | Model downloads; preserve |
| updates/ | concat-host/src/updates.rs:454 | Downloaded installer; keep until upgrade policy confirms |
| ai-journal/ | concat/src/codex_chat/activity.rs:112 | Editing activity history; preserve |
| plugins/, service-connectors.json | concat/src/panes/plugins.rs; settings/services.rs | Extensions and connection configuration; preserve |
These are source-derived candidates, not an observed list of 19 files. Next clean-account test must enumerate relative name, length and hash immediately after uninstall before the next install. Do not delete user data.
