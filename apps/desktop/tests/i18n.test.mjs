import assert from "node:assert/strict";
import test from "node:test";
import { createInstance } from "i18next";
import { en } from "../src/i18n/locales/en.ts";
import { zhCN } from "../src/i18n/locales/zh-CN.ts";
import { transferStatus, transferTitle } from "../src/transfer.ts";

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
    kind: "files",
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

test("text failures describe text on the correct device in both languages", async () => {
  const i18n = createInstance();
  await i18n.init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN }, en: { translation: en } },
  });
  for (const [direction, reason, zh, english] of [
    ["send", "invalid", "对方无法接收这段文本", "Peer can’t accept this text"],
    ["send", "storage", "读取文本失败", "Couldn’t read text"],
    ["send", "peerStorage", "对方接收文本失败", "Peer couldn’t receive text"],
    ["receive", "storage", "接收文本失败", "Couldn’t receive text"],
    ["receive", "peerStorage", "对方读取文本失败", "Peer couldn’t read text"],
  ]) {
    const state = { kind: reason === "invalid" ? "rejected" : "failed", reason };
    const record = { kind: "text", direction, state };
    assert.equal(transferStatus(i18n.getFixedT("zh-CN"), record), zh);
    assert.equal(transferStatus(i18n.getFixedT("en"), record), english);
  }
});

test("text receipt explains the next deadline, the copy actions and text-only errors", async () => {
  const i18n = createInstance();
  await i18n.init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN }, en: { translation: en } },
  });
  assert.equal(i18n.t("receive.nextExpiry", { count: 1 }), "最近一笔将在 1 秒后过期");
  assert.equal(i18n.t("receive.acceptCopy"), "接收并复制");
  assert.equal(i18n.t("receive.acceptView"), "接收并查看");
  await i18n.changeLanguage("en");
  assert.deepEqual(
    [1, 2].map((count) => i18n.t("receive.nextExpiry", { count })),
    ["Next request expires in 1 second", "Next request expires in 2 seconds"],
  );
  for (const { errors, receive } of [zhCN, en]) {
    assert.ok(errors.invalidText && errors.textInterrupted);
    assert.notEqual(errors.invalidText, errors.textInterrupted);
    assert.doesNotMatch(errors.invalidText + errors.textInterrupted, /文件|下载|files?|downloads/i);
    assert.notEqual(receive.copyAll, receive.retryCopy);
    assert.notEqual(receive.copied, receive.receivedAndCopied);
  }
});

test("panel titles show plain text or the relevant file count", async () => {
  const i18n = createInstance();
  await i18n.init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN }, en: { translation: en } },
  });
  const files = {
    kind: "files",
    direction: "send",
    firstFileName: "a.txt",
    fileCount: 3,
    acceptedCount: 1,
  };
  assert.equal(transferTitle(i18n.t, { kind: "text" }), "纯文本");
  assert.equal(transferTitle(i18n.t, files), "a.txt 等 3 个文件");
  assert.equal(transferTitle(i18n.t, { ...files, direction: "receive" }), "a.txt");
  await i18n.changeLanguage("en");
  assert.equal(transferTitle(i18n.t, { kind: "text" }), "Plain text");
});
