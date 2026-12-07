// 把原型样式（docs/ui-redesign/prototype.css + prototype-i.html 内联样式 + 方案 A2 的 prototype-a2.css，后者覆盖前者）限定到 .wbp 作用域，
// 生成 web/control-ui/src/workbench/proto.css，让新工作台直接复用原型的类名与视觉。
// 用法（仓库根目录）：node scripts/scope-prototype-css.cjs
const fs = require("node:fs");
const path = require("node:path");
const root = path.resolve(__dirname, "..");
const postcss = require(path.join(root, "web/control-ui/node_modules/postcss"));
const protoDir = path.join(root, "docs/ui-redesign");
const out = path.join(root, "web/control-ui/src/workbench/proto.css");

const html = fs.readFileSync(path.join(protoDir, "prototype-i.html"), "utf8");
const inline = html.slice(html.indexOf("<style>") + 7, html.indexOf("</style>"));
const a2 = fs.readFileSync(path.join(protoDir, "prototype-a2.css"), "utf8")
  // 原型里的素材路径相对 docs/ui-redesign；控制台的同名素材在 src/assets
  .replace(/url\("assets\/([^"?]+)(\?[^"]*)?"\)/g, 'url("../assets/$1")')
  // 字体：控制台自带 Geist（@fontsource-variable/geist，家族名 Geist Variable）；界面是简体，中文回退到简体字体
  .replace(/"Geist",/g, '"Geist Variable","Geist",')
  .replace(/"Noto Sans TC","PingFang TC","Microsoft JhengHei"/g, '"PingFang SC","Hiragino Sans GB","Microsoft YaHei","Noto Sans SC"')
  .replace(/"Noto Sans TC"/g, '"PingFang SC","Noto Sans SC"');
const ast = postcss.parse(`${fs.readFileSync(path.join(protoDir, "prototype.css"), "utf8")}\n/* ---- prototype-i.html ---- */\n${inline}\n/* ---- prototype-a2.css ---- */\n${a2}`);
const scope = ":where(.wbp)";
ast.walkRules((rule) => {
  if (rule.parent.type === "atrule" && /keyframes/.test(rule.parent.name)) return;
  const selectors = rule.selectors.flatMap((raw) => {
    const sel = raw.trim();
    // 原型自己的页面骨架（#app、html/body、全局滚动条）不进入工作台。
    if (/^(html|body)\b/.test(sel) || sel.startsWith("#app") || sel.startsWith("::-webkit")) return [];
    if (sel === ":root") return [".wbp"];
    if (sel.startsWith("[data-theme")) return [`.wbp${sel}`];
    return [`${scope} ${sel}`];
  });
  if (selectors.length) rule.selectors = selectors;
  else rule.remove();
});
ast.walkAtRules("media", (at) => { if (!at.nodes.length) at.remove(); });
fs.writeFileSync(out, `/* 由 scripts/scope-prototype-css.cjs 从原型样式（方案 I + A2）生成，限定在 .wbp 作用域；改原型后重新生成，不要手改。 */\n${ast.toString()}`);
console.log(`wrote ${path.relative(root, out)}`);
