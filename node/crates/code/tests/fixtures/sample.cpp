#include <vector>

namespace geo {

class Shape {
public:
    virtual double area() const = 0;
    void describe() { }
};

struct Point { int x; int y; };

int distance(const Point& a, const Point& b) {
    return 0;
}

}

void Shape_helper() {}

double geo::Shape::extra() { return 1.0; }

template <typename T>
T maxOf(T a, T b) { return a > b ? a : b; }
