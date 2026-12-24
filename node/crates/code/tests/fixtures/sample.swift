import Foundation

let maxItems = 10

/// A shape.
protocol Shape {
    func area() -> Double
}

struct Circle: Shape {
    var r: Double
    func area() -> Double { return r * r }
}

class Canvas {
    init() {}
    func draw(_ s: Shape) {}
}

enum Direction { case north, south }

extension Canvas {
    func clear() {}
}

func helper(x: Int) -> Int { return x }
