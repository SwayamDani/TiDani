import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import axe from "axe-core";
import { afterEach, expect } from "vitest";

afterEach(() => {
  cleanup();
});

// jsdom has no layout or colour, so axe's contrast check can't run here: npm run check in brand/
// covers contrast instead. "region" wants every element inside a page landmark, which only a
// whole page has; the apps' page tests keep it on.
axe.configure({ rules: [{ id: "color-contrast", enabled: false }, { id: "region", enabled: false }] });

/** Fail with axe's findings when the rendered tree has accessibility violations. */
export async function expectAccessible(root: Element = document.body): Promise<void> {
  const { violations } = await axe.run(root);
  expect(violations.map((v) => `${v.id}: ${v.help} (${v.nodes.map((n) => n.target.join(" ")).join(", ")})`)).toEqual([]);
}
