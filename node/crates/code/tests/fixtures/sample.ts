import { x } from "y";

export interface WombatRequest {
  id: string;
}

export type Id = string | number;

export enum Color { Red, Green }

export const LIMIT = 5;

/** Does a thing. */
export function run<T>(input: T): T {
  return input;
}

export abstract class Service<T> implements Base {
  private cache: Map<string, T> = new Map();
  constructor(private readonly name: string) { super(); }
  get(key: string): T | undefined { return this.cache.get(key); }
  abstract stop(): void;
}

namespace Util {
  export function helper() {}
}

export const arrow = (a: number): number => a * 2;
