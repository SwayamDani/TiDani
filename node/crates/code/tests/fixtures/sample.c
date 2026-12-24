#include <stdio.h>

#define LIMIT 10

struct point {
    int x;
    int y;
};

enum color { RED, GREEN };

typedef struct node { int v; } node_t;

static const int MAXV = 5;

/* Adds. */
int add(int a, int b) {
    return a + b;
}

static void *make(size_t n)
{
    return 0;
}
