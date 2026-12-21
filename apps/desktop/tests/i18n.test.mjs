import assert from "node:assert/strict";
import test from "node:test";
import { createInstance } from "i18next";
import { en } from "../src/i18n/locales/en.ts";
import { zhCN } from "../src/i18n/locales/zh-CN.ts";
import { transferStatus } from "../src/transfer.ts";

function placeholders(messages) {
  return Object.fromEntries(
    Object.entries(messages).map(([key, value]) => {
      if (typeof value === "object") return [key, placeholders(value)];
      assert.ok(value.trim(), key);
      return [key, [...value.matchAll(/{{(\w+)}}/g)].map((match) => match[1]).sort()];
    }),
  );
}

test("English covers every Chinese key and preserves interpolation variables and plural forms", () => {
  const expected = placeholders(zhCN);
  for (const group of [expected, ...Object.values(expected)]) {
    for (const key of Object.keys(group)) {
      if (key.endsWith("_other")) group[key.replace(/_other$/, "_one")] = group[key];
    }
  }
  assert.deepEqual(placeholders(en), expected);
});

test("changing languages reformats the same transfer, file counts and device names", async () => {
  const i18n = createInstance();
  await i18n.init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN }, en: { translation: en } },
    interpolation: { escapeValue: false },
  });
  const record = {
    direction: "send",
    state: { kind: "completed" },
    acceptedCount: 1,
    fileCount: 2,
  };
  assert.equal(transferStatus(i18n.t, record), "已送达 1/2 个文件");
  assert.equal(i18n.t("receive.files", { count: 1 }), "1 个文件");
  await i18n.changeLanguage("en");
  assert.equal(transferStatus(i18n.t, record), "1/2 files delivered");
  assert.deepEqual(
    [0, 1, 2].map((count) => i18n.t("receive.files", { count })),
    ["0 files", "1 file", "2 files"],
  );
  assert.equal(i18n.t("receive.countdown", { count: 1 }), "Auto-decline in 1 second");
  assert.equal(i18n.t("receive.queued", { count: 2 }), "2 more requests waiting");
  assert.equal(i18n.t("actions.sendTo", { name: "设备 A & B" }), "Send to 设备 A & B");
});
