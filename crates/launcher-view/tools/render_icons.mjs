// @author kongweiguang
// 离线图标资产生成工具（仅在需要重新生成 crates/launcher-view/assets/icons 时手动运行）。
// 把 P02 已验收原型 design/assets/icons.js 中的原创 SVG 瓦片栅格化为带透明通道的 168px PNG，
// 并生成亮/暗两版空态插画。脚本只读取本地设计资产，把结果写回本 crate 的 assets/icons；
// 运行前提是本机 Chrome/Edge（复用 design/tests/cdp.mjs），不参与运行时、测试或打包。
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const crateDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const repoDesign = path.resolve(crateDir, '../../../../design');
const outDir = path.join(crateDir, 'assets/icons');
const tmpDir = path.join(process.env.TEMP || process.cwd(), 'runba-p09-icons');
fs.mkdirSync(outDir, { recursive: true });
fs.mkdirSync(tmpDir, { recursive: true });

const { BrowserSession } = await import(pathToFileURL(path.join(repoDesign, 'tests/cdp.mjs')).href);
const iconsSource = fs.readFileSync(path.join(repoDesign, 'assets/icons.js'), 'utf8');
const sandbox = { window: {} };
new Function('window', iconsSource)(sandbox.window);
const { APP_ICON_DEFS } = sandbox.window.RunbaIcons;
const names = Object.keys(APP_ICON_DEFS);

const CELL = 168;
const TILE = 144;
const COLS = 8;
const rows = Math.ceil(names.length / COLS);

// 空态插画沿用原型 app.js 的 emptyArt() 路径，颜色按双主题 token 注入。
function emptyArt(theme, x, y) {
  const svg = '<svg viewBox="0 0 120 92" fill="none" xmlns="http://www.w3.org/2000/svg">' +
    '<rect x="7" y="18" width="19" height="19" rx="5.5" stroke="currentColor" stroke-opacity=".5"/>' +
    '<rect x="31" y="11" width="19" height="19" rx="5.5" stroke="currentColor" stroke-opacity=".32"/>' +
    '<rect x="11" y="43" width="19" height="19" rx="5.5" stroke="currentColor" stroke-opacity=".32"/>' +
    '<rect x="78" y="12" width="13" height="13" rx="4" stroke="currentColor" stroke-opacity=".38"/>' +
    '<circle cx="55" cy="47" r="19" stroke="var(--accent)" stroke-opacity=".85" stroke-width="1.8"/>' +
    '<path d="M68 61l12 12" stroke="var(--accent)" stroke-opacity=".95" stroke-width="2.6" stroke-linecap="round"/>' +
    '<path d="M55 38v18M46 47h18" stroke="currentColor" stroke-opacity=".5" stroke-linecap="round"/>' +
    '<circle cx="93" cy="66" r="3.4" fill="var(--match)" fill-opacity=".95"/>' +
    '<circle cx="38" cy="72" r="1.8" fill="currentColor" fill-opacity=".4"/>' +
    '</svg>';
  return `<div class="empty ${theme}" data-empty="${theme}" style="left:${x}px;top:${y}px">${svg}</div>`;
}

const tileMarkup = names.map((name, i) => {
  const def = APP_ICON_DEFS[name];
  const x = (i % COLS) * CELL;
  const y = Math.floor(i / COLS) * CELL;
  return `<div class="wrap" data-name="${name}" style="left:${x}px;top:${y}px"><span class="tile" style="--ia:${def.a};--ib:${def.b}"><svg viewBox="0 0 48 48" xmlns="http://www.w3.org/2000/svg">${def.svg}</svg></span></div>`;
}).join('');

const html = `<!doctype html><html><head><meta charset="utf-8"><style>
  html, body { margin: 0; padding: 0; background: transparent; }
  .page { position: relative; width: ${COLS * CELL}px; height: ${rows * CELL}px; }
  .wrap { position: absolute; width: ${CELL}px; height: ${CELL}px; padding: 12px; box-sizing: border-box; }
  .tile { display: block; width: ${TILE}px; height: ${TILE}px; border-radius: 38px; overflow: hidden; position: relative;
    background: linear-gradient(152deg, var(--ia) 0%, var(--ib) 100%);
    box-shadow: inset 0 3px 0 rgba(255,255,255,.2), inset 0 0 0 3px rgba(255,255,255,.055),
      0 3px 8px -2px rgba(0,0,0,.28), 0 8px 22px -10px rgba(0,0,0,.3); }
  .tile::after { content: ""; position: absolute; inset: 0; border-radius: inherit;
    background: linear-gradient(180deg, rgba(255,255,255,.10), transparent 46%); pointer-events: none; }
  .tile svg { display: block; width: 100%; height: 100%; }
  .empty { position: absolute; width: 118px; height: 92px; }
  .empty.dark { --accent: #6E7DFF; --match: #FFB067; color: #8D909A; }
  .empty.light { --accent: #526DFF; --match: #B4570A; color: #767B86; }
  .empty svg { width: 100%; height: 100%; display: block; }
</style></head><body><div class="page">${tileMarkup}${emptyArt('dark', 0, rows * CELL)}${emptyArt('light', 140, rows * CELL)}</div>
<script>window.__READY__ = true;</script></body></html>`;

const htmlPath = path.join(tmpDir, 'icons.html');
fs.writeFileSync(htmlPath, html, 'utf8');
const session = new BrowserSession({ width: COLS * CELL + 300, height: rows * CELL + 140, dpr: 1 });
await session.start();
try {
  await session.send('Page.navigate', { url: pathToFileURL(htmlPath).href });
  await session.waitFor('window.__READY__ === true', 10000);
  // 透明底必须同时覆盖 Chrome 默认背景，否则截图是不带 alpha 的 RGB（白底方块）。
  await session.send('Emulation.setDefaultBackgroundColorOverride', {
    color: { r: 0, g: 0, b: 0, a: 0 }
  });
  const rects = await session.evaluate(`(${JSON.stringify(names)}).map(name => {
    const el = document.querySelector('[data-name="' + name + '"]');
    const r = el.getBoundingClientRect();
    return { name, x: r.left, y: r.top, width: r.width, height: r.height };
  })`);
  for (const rect of rects) {
    const shot = await session.send('Page.captureScreenshot', {
      format: 'png',
      omitBackground: true,
      captureBeyondViewport: true,
      clip: { x: rect.x, y: rect.y, width: rect.width, height: rect.height, scale: 1 }
    });
    fs.writeFileSync(path.join(outDir, rect.name + '.png'), Buffer.from(shot.data, 'base64'));
  }
  const empties = await session.evaluate(`['dark','light'].map(theme => {
    const el = document.querySelector('[data-empty="' + theme + '"]');
    const r = el.getBoundingClientRect();
    return { theme, x: r.left, y: r.top, width: r.width, height: r.height };
  })`);
  for (const rect of empties) {
    const shot = await session.send('Page.captureScreenshot', {
      format: 'png',
      omitBackground: true,
      captureBeyondViewport: true,
      clip: { x: rect.x, y: rect.y, width: rect.width, height: rect.height, scale: 3 }
    });
    fs.writeFileSync(path.join(outDir, 'empty-' + rect.theme + '.png'), Buffer.from(shot.data, 'base64'));
  }
  console.log(`已生成 ${rects.length} 个应用图标与 2 张空态插画 -> ${outDir}`);
} finally {
  await session.close();
}
