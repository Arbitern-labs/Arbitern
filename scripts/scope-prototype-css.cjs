// 把方案 I 原型样式（docs/ui-redesign/prototype.css + prototype-i.html 内联样式）限定到 .wbp 作用域，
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
const ast = postcss.parse(`${fs.readFileSync(path.join(protoDir, "prototype.css"), "utf8")}\n/* ---- prototype-i.html ---- */\n${inline}`);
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
fs.writeFileSync(out, `/* 由 scripts/scope-prototype-css.cjs 从方案 I 原型样式生成，限定在 .wbp 作用域；改原型后重新生成，不要手改。 */\n${ast.toString()}`);
console.log(`wrote ${path.relative(root, out)}`);
