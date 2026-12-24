//! Binary-size probe: the smallest program that loads a model and embeds.
//! Compared with `size_baseline` (same profile, no embedding) to measure what
//! the crate adds to a shipped binary. See README.md, "Binary size".

fn main() -> Result<(), embed::Error> {
    let dir = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let e = embed::Embedder::load(dir, embed::Options::new(1))?;
    let v = e.embed_query("size probe")?;
    println!("{} {}", e.identity(), embed::sign_bits(&v).len());
    Ok(())
}
