import assert from "node:assert/strict";
import { test } from "node:test";
import type { JsonObject } from "./types.ts";
import { freeId, hasList, inverse, merged, replacing, slug } from "./util.ts";

void test("the inverse patch brings the config back", () => {
  const config: JsonObject = { models: [{ provider: "a" }], skills: { night: true }, alice: { enabled: false } };
  const patch: JsonObject = { models: [], skills: { night: false, radio: false }, alice: { enabled: true }, timezone: "UTC" };
  assert.deepEqual(inverse(config, patch), {
    models: [{ provider: "a" }],
    skills: { night: true, radio: null },
    alice: { enabled: false },
    timezone: null,
  });
});

void test("a key taken out of a map becomes null in the patch", () => {
  assert.deepEqual(replacing({ stations: { a: "1", b: "2" }, url: "x" }, { stations: { b: "3" } }), {
    url: null,
    stations: { a: null, b: "3" },
  });
});

void test("merged keeps the defaults it does not override", () => {
  const defaults: JsonObject = { alice: { enabled: true, voice: "v" } };
  assert.deepEqual(merged(defaults, { alice: { enabled: false } }), { alice: { enabled: false, voice: "v" } });
  assert.deepEqual(defaults, { alice: { enabled: true, voice: "v" } });
});

void test("a list anywhere in a patch is seen", () => {
  assert.equal(hasList({ router: { rules: [] } }), true);
  assert.equal(hasList({ skills: { night: true } }), false);
});

void test("ids fit the folder rule", () => {
  assert.equal(slug("Дом по MCP"), "dom_po_mcp");
  assert.equal(slug("3 щуки!"), "schuki");
  assert.match(slug("х".repeat(80)), /^[a-z][a-z0-9_]{0,31}$/);
  assert.equal(freeId("server", ["server", "server2"]), "server3");
});
