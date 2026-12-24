package com.example;

import java.util.List;

/** A ledger. */
public class Ledger<T> extends Base implements Auditable {
    static final int LIMIT = 5;
    private int count;

    public Ledger() { }

    /** Reconciles. */
    public int reconcile(List<T> items) {
        return items.size();
    }

    static class Inner {
        void go() { }
    }
}

interface Auditable {
    void audit();
}

enum Mode { A, B }

record Pair(int a, int b) { }
