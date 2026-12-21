import assert from "node:assert/strict";

export const twoFrames = (cdp) =>
  cdp.evaluate("new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))");

export async function toggleSettings(cdp, expectedOpen) {
  await cdp.evaluate('document.querySelector(".settings-button").click()');
  await twoFrames(cdp);
  assert.equal(await cdp.evaluate('!!document.querySelector(".settings-page")'), expectedOpen);
}

export async function setTheme(cdp, theme) {
  const readTheme = () => cdp.evaluate('document.querySelector(".app").dataset.theme');
  if ((await readTheme()) === theme) return;
  await toggleSettings(cdp, true);
  await cdp.evaluate(`document.querySelector('input[name="theme"][value="${theme}"]').click()`);
  await twoFrames(cdp);
  assert.equal(await readTheme(), theme);
  await cdp.evaluate(`document.querySelector('.settings-page [aria-label="返回"]').click()`);
  await twoFrames(cdp);
}
