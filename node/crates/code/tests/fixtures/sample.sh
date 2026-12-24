#!/usr/bin/env bash
set -e

MAX_ITEMS=10
readonly LIMIT=5

# Greets.
greet() {
  echo "hello $1"
}

function cleanup {
  rm -rf /tmp/x
}

greet world
