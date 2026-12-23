//! Writes `LAYERS.md`.

use hitari_layers::{LAYERS, page, read, root};

fn main() -> std::io::Result<()> {
    std::fs::write(root().join("LAYERS.md"), page(LAYERS, &read(root())))
}
