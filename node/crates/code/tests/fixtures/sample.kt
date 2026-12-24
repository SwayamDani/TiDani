package com.example

import kotlin.math.max

const val LIMIT = 10

/** A repo. */
class Repo(val name: String) {
    companion object {
        fun create(): Repo = Repo("x")
    }

    fun fetch(id: Int): String {
        return "x"
    }
}

interface Store {
    fun save()
}

object Registry {
    fun register() {}
}

enum class Level { LOW, HIGH }

fun topLevel(a: Int): Int = a + 1
