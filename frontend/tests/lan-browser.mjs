import { chromium } from "playwright-core"
import assert from "node:assert/strict"
const browser = await chromium.launch({
  executablePath: process.env.CHROMIUM,
  headless: true,
  args: [
    "--disable-gpu",
    "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    "--ozone-platform=headless",
    "--disable-background-networking",
  ],
})
try {
  const page = await browser.newPage({
    viewport: { width: 375, height: 815 },
    isMobile: true,
    hasTouch: true,
  })
  const failures = []
  page.on("pageerror", (e) => failures.push(e.message))
  await page.goto(process.env.TEST_PAIR)
  await page.waitForTimeout(1400)
  assert(!page.url().includes("pair="))
  await page.waitForSelector("body.ready", { timeout: 5000 })
  await page.reload()
  await page.waitForSelector("body.ready", { timeout: 5000 })
  for (let name of [
    "dashboard",
    "lists",
    "strategies",
    "proxy",
    "telegram",
    "settings",
  ]) {
    await page.evaluate((n) => (location.hash = n), name)
    await page.waitForTimeout(400)
    assert.equal(
      await page.evaluate(() => document.body.scrollWidth),
      375,
      name
    )
  }
  await page.evaluate(() => (location.hash = "lists"))
  await page.getByTestId("service-search").fill("Ватсап")
  await page
    .getByText("Добавить в zapret", { exact: true })
    .click({ timeout: 5000 })
  await page.getByTestId("service-search").fill("WhatsApp")
  await page
    .getByText("Уже в zapret", { exact: true })
    .waitFor({ timeout: 5000 })
  const ok = await page.evaluate(async () => {
    async function rpc(method, ...args) {
      return (
        await fetch("/api", {
          method: "POST",
          headers: {
            "X-Chimera-Token": sessionStorage.getItem("chimera-session"),
            "Content-Type": "application/json",
          },
          body: JSON.stringify({ method, args }),
        })
      ).json()
    }
    return (
      (await rpc("lists_save", "sample", "test.example\n")).ok &&
      (await rpc("lists_read", "sample")).data === "test.example\n"
    )
  })
  assert(ok)
  assert.deepEqual(failures, [])
} finally {
  await browser.close()
}
