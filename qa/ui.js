// Scripted browser session driven by qa/infra.py: reads a JSON spec on stdin.
// Steps: {goto:url} {wait:ms} {click:selector} {shot:path, full?:bool}
//        {eval:"js expr", as:"name"} {waitFor:selector} {dialogs:true}
const { chromium } = require('playwright');

(async () => {
  let input = '';
  for await (const chunk of process.stdin) input += chunk;
  const spec = JSON.parse(input);
  const browser = await chromium.launch();
  const ctx = await browser.newContext({ viewport: spec.viewport, deviceScaleFactor: 1 });
  const page = await ctx.newPage();
  const out = { values: {}, console: [], pageErrors: [], dialogs: [], requestsFailed: 0 };
  page.on('console', m => { if (m.type() === 'error') out.console.push(m.text()); });
  page.on('pageerror', e => out.pageErrors.push(String(e)));
  page.on('dialog', async d => { out.dialogs.push(d.message()); await d.dismiss(); });
  page.on('requestfailed', () => out.requestsFailed++);
  for (const s of spec.steps) {
    try {
      if (s.goto) await page.goto(s.goto, { waitUntil: 'domcontentloaded', timeout: 10000 });
      else if (s.wait) await page.waitForTimeout(s.wait);
      else if (s.click) await page.click(s.click, { timeout: 5000 });
      else if (s.waitFor) await page.waitForSelector(s.waitFor, { timeout: s.timeout || 8000 });
      else if (s.shot) await page.screenshot({ path: s.shot, fullPage: !!s.full });
      else if (s.eval) out.values[s.as] = await page.evaluate(s.eval);
    } catch (e) {
      out.values[(s.as || 'step') + '_error'] = String(e).slice(0, 300);
    }
  }
  await browser.close();
  process.stdout.write(JSON.stringify(out));
})();
