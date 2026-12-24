# 0001 Single library, selectable capabilities

Accepted. Keep a single core crate with internal boundaries, plus two consuming packages. Cargo features control optional services and individual loader adapters. Minimal builds must run the resolver independently. Check transitive dependencies on Rust 1.85 before adopting new components. Keep private operational state and raw measurements out of release history.
