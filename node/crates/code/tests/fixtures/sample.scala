package com.example

import scala.collection.mutable

val MaxItems = 10

/** A repo. */
class Repo(name: String) {
  def fetch(id: Int): String = "x"
  val limit = 3
}

object Registry {
  def register(): Unit = {}
}

trait Store {
  def save(): Unit
}

case class Pair(a: Int, b: Int)

def helper(x: Int): Int = x + 1

enum Color { case Red, Green }
