import fs from "fs";

export const MAX = 10;
const handler = (req, res) => {
  const inner = 5;
  return res;
};

/** Adds numbers. */
export function add(a, b) {
  return a + b;
}

class Animal extends Base {
  constructor(name) { super(); this.name = name; }
  speak() { return "..."; }
  static create() { return new Animal("x"); }
}

const legacy = function () { return 1; };
let counter = 0;
