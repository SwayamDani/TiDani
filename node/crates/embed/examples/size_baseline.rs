//! Binary-size baseline for `size_probe`: same profile, no embedding.

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    println!("{dir}");
}
