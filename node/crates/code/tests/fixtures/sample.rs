//! Crate docs.
use std::fmt;

pub const MULVOM_LIMIT: usize = 3;
static GLOBAL: u8 = 1;

/// A point.
#[derive(Debug, Clone)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

pub enum Shape {
    Circle(f64),
    Square(f64),
}

pub trait Area {
    fn area(&self) -> f64;
    fn name(&self) -> String { String::new() }
}

impl Point {
    /// Creates a point.
    pub fn new(x: i32, y: i32) -> Self {
        Point { x, y }
    }
}

impl Area for Shape {
    fn area(&self) -> f64 { 0.0 }
}

pub mod util {
    pub fn helper() {}
}

type Alias = Vec<u8>;

/// Computes the checksum of a Platypus packet.
pub fn platypus_checksum(data: &[u8]) -> u32 { data.iter().map(|b| *b as u32).sum() }

macro_rules! twice { ($e:expr) => { $e + $e }; }
