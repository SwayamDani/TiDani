import { describe, expect, it } from "vitest";
import { parsePersonName, PERSON_NAME_MAX } from "../src/index.ts";

describe("a person's name", () => {
  it("is trimmed, and taken up to its limit in code points", () => {
    expect(parsePersonName("  Ada Lovelace ")).toEqual({ ok: true, name: "Ada Lovelace" });
    expect(parsePersonName("😀".repeat(PERSON_NAME_MAX))).toEqual({ ok: true, name: "😀".repeat(PERSON_NAME_MAX) });
    expect(parsePersonName("Zoë Ñúñez-李")).toEqual({ ok: true, name: "Zoë Ñúñez-李" });
  });

  it("is refused empty, too long, not a string, or with control characters", () => {
    expect(parsePersonName("   ")).toEqual({ ok: false, msg: "String should have at least 1 character", type: "string_too_short" });
    expect(parsePersonName("a".repeat(PERSON_NAME_MAX + 1))).toEqual({ ok: false, msg: "String should have at most 80 characters", type: "string_too_long" });
    expect(parsePersonName(42)).toEqual({ ok: false, msg: "Input should be a valid string", type: "string_type" });
    expect(parsePersonName(null)).toMatchObject({ ok: false, type: "string_type" });
    for (const bad of ["Ada\u0000", "Ada\nLovelace", "Ada\u007f", "Ada\u0085", "Ada\ud800"]) {
      expect(parsePersonName(bad)).toEqual({ ok: false, msg: "Value error, name must not contain control characters", type: "value_error" });
    }
  });
});
