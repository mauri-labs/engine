// Run with node qa/web-widgets.mjs after installing the tools/ dependencies.
import { createRequire } from 'node:module'
import assert from 'node:assert/strict'

const { chromium } = createRequire(new URL('../tools/package.json', import.meta.url))('playwright-core')
const browser = await chromium.launch({ channel: 'chrome' })
try {
  for (const width of [320, 375, 720, 1100]) {
    const page = await browser.newPage({ viewport: { width, height: 800 } })
    await page.goto(new URL('../examples/web-widgets/index.html', import.meta.url).href)
    const rain = page.locator('input[name=rain]')
    await page.locator('label.mauri-toggle').first().click()
    assert.equal(await rain.isChecked(), false)
    await page.getByRole('button', { name: 'Сбросить' }).click()
    assert.equal(await rain.isChecked(), true)
    await page.locator('#race-prep').focus()
    for (const tab of ['prep', 'start', 'log']) {
      if (tab !== 'prep') await page.keyboard.press('ArrowRight')
      assert.equal(await page.locator('#board-' + tab).isVisible(), true)
      assert.equal(await page.locator('.mauri-board:visible').count(), 1)
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
    }
    const cells = page.locator('td.mauri-time, td.mauri-gap')
    assert.equal(await cells.count(), 12)
    assert.ok(await cells.evaluateAll(list => list.every(c => c.scrollWidth <= c.clientWidth)))
    assert.ok(await page.locator('.mauri-table-wrap').evaluate(w => w.scrollWidth <= w.clientWidth))
    await page.close()
    console.log('ok', width)
  }
} finally {
  await browser.close()
}
