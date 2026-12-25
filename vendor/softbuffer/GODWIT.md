# softbuffer 0.4.8, vendored for Godwit

Upstream: https://github.com/rust-windowing/softbuffer (MIT OR Apache-2.0, see
the LICENSE files). Used through `[patch.crates-io]` in the workspace
`Cargo.toml`. Redo the change when upgrading, unless upstream has it.

Changes from the published 0.4.8:

- `src/backends/wayland/buffer.rs` (`WaylandBuffer::resize`): a resized buffer
  has age 0. Upstream keeps the old age, so after a window resize Slint's
  software renderer treated the new buffer as still holding an earlier frame and
  repainted only the changed areas, leaving the rest of the window wrong.
