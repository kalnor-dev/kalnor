import { test } from "node:test";
import assert from "node:assert/strict";
import { validate, type Schema } from "../src/validate.ts";

const norm = (f: { pfad: string; code: string }[]) => f.map((x) => `${x.pfad}|${x.code}`).sort();
const pruefe = (s: Schema, w: unknown, erwartet: string[]) => assert.deepEqual(norm(validate(s, w)), erwartet.sort());

test("Typen", () => {
  pruefe({ type: "string" }, "a", []);
  pruefe({ type: "string" }, 1, ["$|type"]);
  pruefe({ type: "number" }, NaN, ["$|type"]);
  pruefe({ type: "number" }, "1", ["$|type"]);
  pruefe({ type: "boolean" }, 0, ["$|type"]);
  pruefe({ type: "array" }, {}, ["$|type"]);
  pruefe({ type: "object" }, [], ["$|type"]);
  pruefe({ type: "object" }, null, ["$|type"]);
  pruefe({ type: "string" }, undefined, ["$|type"]);
});

test("nullable", () => {
  pruefe({ type: "string", nullable: true }, null, []);
  pruefe({ type: "string" }, null, ["$|type"]);
  pruefe({ type: "string", nullable: true, minLength: 3 }, "a", ["$|minLength"]);
});

test("string", () => {
  const s: Schema = { type: "string", minLength: 2, maxLength: 4, pattern: "^[a-z]+$" };
  pruefe(s, "abc", []);
  pruefe(s, "a", ["$|minLength"]);
  pruefe(s, "abcde", ["$|maxLength"]);
  pruefe(s, "A1", ["$|pattern"]);
  pruefe(s, "ab", []);
  pruefe(s, "abcd", []);
  pruefe({ type: "string", pattern: "b" }, "abc", []);
});

test("number", () => {
  const s: Schema = { type: "number", min: 0, max: 10, integer: true };
  pruefe(s, 0, []);
  pruefe(s, 10, []);
  pruefe(s, -1, ["$|min"]);
  pruefe(s, 11, ["$|max"]);
  pruefe(s, 2.5, ["$|integer"]);
  pruefe(s, -0.5, ["$|min", "$|integer"]);
});

test("array", () => {
  const s: Schema = { type: "array", minItems: 2, items: { type: "number" } };
  pruefe(s, [1, 2], []);
  pruefe(s, [1], ["$|minItems"]);
  pruefe(s, [1, "x", 3, null], ["$[1]|type", "$[3]|type"]);
  pruefe({ type: "array" }, [1, "x"], []);
});

test("object", () => {
  const s: Schema = {
    type: "object",
    required: ["name", "tags"],
    properties: {
      name: { type: "string", minLength: 1 },
      tags: { type: "array", items: { type: "string" } },
      alter: { type: "number", integer: true },
    },
  };
  pruefe(s, { name: "x", tags: [] }, []);
  pruefe(s, {}, ["$.name|required", "$.tags|required"]);
  pruefe(s, { name: undefined, tags: [] }, ["$.name|required"]);
  pruefe(s, { name: "", tags: ["a", 2], alter: 1.5 }, ["$.name|minLength", "$.tags[1]|type", "$.alter|integer"]);
  pruefe(s, { name: "x", tags: [], extra: 1 }, []);
  pruefe({ ...s, additionalProperties: false }, { name: "x", tags: [], extra: 1, mehr: 2 }, ["$.extra|additional", "$.mehr|additional"]);
  pruefe({ type: "object", additionalProperties: false }, { a: 1 }, ["$.a|additional"]);
});

test("verschachtelt", () => {
  const s: Schema = {
    type: "object",
    properties: {
      items: {
        type: "array",
        items: { type: "object", required: ["id"], properties: { id: { type: "number" }, name: { type: "string", nullable: true } } },
      },
    },
  };
  pruefe(s, { items: [{ id: 1, name: null }, { name: 5 }, 7] }, ["$.items[1].id|required", "$.items[1].name|type", "$.items[2]|type"]);
});

test("enum", () => {
  pruefe({ type: "string", enum: ["a", "b"] }, "a", []);
  pruefe({ type: "string", enum: ["a", "b"] }, "c", ["$|enum"]);
  pruefe({ type: "number", enum: [1, 2] }, 3, ["$|enum"]);
  pruefe({ type: "number", enum: [1, 2] }, "1", ["$|type"]);
  pruefe({ type: "object", properties: { m: { type: "string", enum: ["x"] } } }, { m: "y" }, ["$.m|enum"]);
});
