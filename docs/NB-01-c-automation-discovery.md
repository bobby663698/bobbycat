# NB-01-c Automation discovery
- Listing::new uses std::process::id() and the actual bound socket (concat-server/src/discovery.rs).
- Server::start writes the listing only after the HTTP JSON listener is bound (concat-server/src/lib.rs:300). It replaces the previous file atomically. SettingsMsg::Restore calls apply_server. Disabled automation intentionally does not start a public server.
- Codex chat uses its own temporary loopback bridge without a discovery file, so a connected chat does not imply automation.json is refreshed.
- Local read-only observation: old Roaming automation.json names pid 27076, 127.0.0.1:7420, version 0.3.1; named process absent. This is consistent with the documented stale-file behavior after abnormal exit, not proof of an incorrect PID on successful server startup.
- No product change in this item. Re-test a successful public Automation start in a fresh interactive account, comparing current process PID and bound port without logging the token. Also check ordinary close and crash recovery. Actual port and fresh startup not yet verified.
