# Delivery gates

Track each case against a commit and OS. A completed run includes the command, outcome and reproducible evidence location. For graphical tests record menu visibility and normal exit. Capture failures and reruns separately. Redact all account data.

| Gate | Cases | Initial state |
|---|---|---|
| Automation | Linux, macOS, Windows, Rust 1.85, locked feature matrix, independent Rust host | Pending |
| macOS vanilla | 1.5.2, 1.6.4, 1.12.2, 1.18.2, 1.21.11, 26.3 | Pending |
| macOS loaders | Fabric, Quilt, legacy and modern Forge, NeoForge with real processors | Pending |
| Deployment | Java 8, 17, 21, 25 discovery, selection, deployment and interrupted repair | Pending |
| Recovery | Cold install, warm launch, corruption, restart and download resume | Pending |
| Microsoft | Live consent, persisted refresh and sign-out | Pending |
| Linux and Windows graphical | One modern vanilla and one loader per platform | Pending |
| Review | Every finding, P0 and P1 closure, performance comparisons and delivered refs | Pending |

Use isolated per-case roots. Reopen unresolved cases when a later revision invalidates evidence. A CLI dry run only verifies command construction.
