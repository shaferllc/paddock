// Contact sheets from a shots dir: node ../scripts/sheet.mjs <dir> [dark|light]  -> <dir>/sheetN-<scheme>.png (3x3 per sheet)
import { createRequire } from "node:module";
import { readdirSync, writeFileSync } from "node:fs";
const { webkit } = createRequire(process.cwd() + "/")("playwright");
const dir = process.argv[2], scheme = process.argv[3] || "dark";
const fs = readdirSync(dir).filter((f) => f.endsWith(`-${scheme}.png`) && !f.startsWith("sheet")).sort();
const b = await webkit.launch(); const page = await b.newPage({ viewport: { width: 1920, height: 1230 } });
for (let n = 0; n * 9 < fs.length; n++) {
  const html = `<body style="margin:0;background:#000;display:grid;grid-template-columns:repeat(3,640px)">${fs.slice(n * 9, n * 9 + 9).map((f) => `<div style="position:relative"><img src="file://${dir}/${f}" width=640><b style="position:absolute;left:6px;top:4px;color:#fff;background:#000a;font:12px sans-serif;padding:1px 4px">${f}</b></div>`).join("")}</body>`;
  writeFileSync(`${dir}/sheet.html`, html);
  await page.goto(`file://${dir}/sheet.html`); await page.waitForTimeout(400);
  await page.screenshot({ path: `${dir}/sheet${n}-${scheme}.png` });
}
await b.close();
