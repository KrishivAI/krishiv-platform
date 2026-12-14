# Golden event lines

`v1.jsonl`: one line per `krishiv.event.v1` kind, written field for field from the engine's
`QueryEvent::to_json` and `UsageRecord::to_json` (`crates/krishiv-session/src/events.rs`, engine main
`66ceac11e`). Not captured from an engine run: when the engine ships a captured fixture, replace these with it.
