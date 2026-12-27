//! Draws the app window into PNG files, without showing it: cargo run --example window_shot -- <folder>

fn main() {
    let dir = std::env::args().nth(1).expect("folder");
    expose_desk::app::preview::render(std::path::Path::new(&dir));
}
