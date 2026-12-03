# ocean-dap

`src/lib.rs` owns DAP request correlation, framing, deadlines, and bounded
output capture over caller-owned I/O. Keep the crate independent of Ocean
permissions, adapter discovery, process lifecycle, and HTTP routing. The
daemon owns those decisions and closes the client when a session is canceled.
Adapter reverse requests receive a failure response.

Verify with `cargo test --locked -p ocean-dap --lib` and
`cargo clippy --locked -p ocean-dap --all-targets -- -D warnings`.
The fake adapter uses in-memory streams.
