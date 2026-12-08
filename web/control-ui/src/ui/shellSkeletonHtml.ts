// 启动骨架：JS 与访问检查完成前先画出工作台的轮廓（顶栏、三栏、记录面板、状态栏），不显示“正在读取”文字。
//
// 这是唯一的一份：构建时由 vite.config.ts 注入 index.html（样式进 <head>，标记进 #root），访问检查期间
// AuthGate 渲染同一份标记。几何必须与工作台一致，否则切到工作台骨架（WorkbenchSkeleton）时边缘会跳：
//   - 网格同 workbench.css 的 .wb / .wb-main.a2w：顶栏 58、栏间距 10、分隔条 4、记录面板 250（收起 46）、状态栏 30；
//   - 栏宽同 proto.css：默认 272 / 340，861–1365px 为 256 / 308，≥1800px 为 300 / 372；≤860px 单栏 + 底部导航；
//   - 栏内的占位块与 WorkbenchSkeleton、Terminal 加载行一一对应；改其中一处时同步另一处。
// 记录面板是否收起由 index.html 的内联脚本按 Workbench 的同一规则（本地记录，否则窗口高 < 900）预先标在 <html> 上。

const sk = (style: string, cls = "") => `<i${cls ? ` class="${cls}"` : ""} style="${style}"></i>`;

const watchRows = Array.from({ length: 6 }, (_, i) =>
  `<div class="bs-row" style="opacity:${(1 - i * 0.12).toFixed(2)}">${sk("width:28px;height:28px;border-radius:14px")}<span class="bs-colm">${sk("width:40%;height:11px")}${sk("width:70%;height:9px")}</span>${sk("width:52px")}</div>`).join("");
const sideRows = Array.from({ length: 5 }, () => `<div class="bs-row">${sk("width:35%;height:10px")}${sk("width:30%;height:10px")}</div>`).join("");
const termCols = [18, 10, 12, 14, 14, 12];
const termRows = Array.from({ length: 4 }, (_, i) =>
  `<div class="bs-trow">${termCols.map((c) => sk(`width:${c}%;opacity:${(1 - i * 0.12).toFixed(2)}`)).join("")}</div>`).join("");

export const SHELL_SKELETON_HTML = `<div class="boot-shell" role="status" aria-busy="true"><span class="boot-sr">Arbitern</span>`
  + `<div class="bs-top">${sk("width:93px;height:30px;border-radius:8px")}${sk("width:227px;height:38px;border-radius:12px", "bs-pages")}${sk("width:380px;height:36px;border-radius:12px", "bs-cmd")}<span class="bs-right">${sk("width:191px;height:34px;border-radius:10px", "bs-bal")}${sk("width:114px;height:32px;border-radius:10px")}</span></div>`
  + `<div class="bs-main">`
  + `<div class="bs-pane bs-c1"><div class="bs-head">${sk("width:60px")}${sk("width:120px;height:22px;border-radius:6px")}</div>${sk("width:100%;height:84px;border-radius:8px")}<div class="bs-head">${sk("width:150px;height:22px;border-radius:11px")}</div>${watchRows}</div>`
  + `<div class="bs-pane bs-c2"><div class="bs-head">${sk("width:36px;height:36px;border-radius:18px")}<span class="bs-colm">${sk("width:90px;height:16px")}${sk("width:140px;height:10px")}</span></div>${sk("width:100%;height:92px;border-radius:8px")}<div class="bs-head">${sk("width:260px;height:24px;border-radius:6px")}</div>${sk("border-radius:8px", "bs-fill")}</div>`
  + `<div class="bs-pane bs-c3"><div class="bs-head">${sk("width:90px;height:14px")}${sk("width:56px;height:20px;border-radius:10px")}</div>${sk("width:100%;height:110px;border-radius:8px")}${sideRows}${sk("width:100%;height:36px;border-radius:8px;margin-top:auto")}</div>`
  + `</div><div class="bs-split"></div>`
  + `<div class="bs-term"><div class="bs-tbar">${[63, 63, 63, 76, 63, 63].map((w) => sk(`width:${w}px;height:30px;border-radius:9px`)).join("")}${sk("width:57px;height:28px;border-radius:9px;margin-left:auto")}</div><div class="bs-tbody">${termRows}</div></div>`
  + `<div class="bs-foot">${sk("width:420px;height:8px")}${sk("width:200px;height:8px;margin-left:auto")}</div>`
  + `<div class="bs-nav"></div></div>`;

export const SHELL_SKELETON_CSS = [
  "html,body{margin:0;background:#0f0f11}",
  ".boot-shell{position:fixed;inset:0;z-index:0;display:grid;grid-template-rows:58px minmax(0,1fr) 4px 250px 30px;background:#0f0f11;--bs-w1:272px;--bs-w3:340px}",
  ".bs-tmin .boot-shell{grid-template-rows:58px minmax(0,1fr) 4px 46px 30px}",
  ".boot-shell *{box-sizing:border-box}",
  ".boot-shell i{display:inline-block;flex:none;height:12px;border-radius:4px;background:rgba(255,255,255,.07);position:relative;overflow:hidden}",
  ".boot-shell i::after{content:\"\";position:absolute;inset:0;transform:translateX(-100%);background:linear-gradient(90deg,transparent,rgba(255,255,255,.06),transparent)}",
  "@media (prefers-reduced-motion:no-preference){.boot-shell i::after{animation:boot-sweep 1.4s ease-in-out infinite}}",
  "@keyframes boot-sweep{to{transform:translateX(100%)}}",
  ".bs-top{position:relative;display:flex;align-items:center;gap:16px;padding:0 4px;background:#18181b}",
  ".bs-top .bs-cmd{position:absolute;left:50%;transform:translateX(-50%)}",
  ".bs-right{display:flex;align-items:center;gap:8px;margin-left:auto}",
  ".bs-main{display:grid;grid-template-columns:var(--bs-w1) minmax(0,1fr) var(--bs-w3);gap:10px;padding:0 10px;min-height:0}",
  ".bs-pane{display:flex;flex-direction:column;gap:12px;padding:14px;min-width:0;min-height:0;overflow:hidden;background:#18181b;border:1px solid rgba(255,255,255,.07);border-radius:14px}",
  ".bs-head{display:flex;align-items:center;justify-content:space-between;gap:10px}",
  ".bs-row{display:flex;align-items:center;justify-content:space-between;gap:10px;min-height:44px}",
  ".bs-colm{flex:1;display:flex;flex-direction:column;gap:6px;min-width:0}",
  ".boot-shell .bs-fill{flex:1;width:100%;min-height:200px}",
  ".bs-split{background:rgba(255,255,255,.07)}",
  ".bs-term{display:flex;flex-direction:column;min-height:0;overflow:hidden;margin:0 10px;background:#18181b;border:1px solid rgba(255,255,255,.07);border-radius:14px}",
  ".bs-tbar{display:flex;align-items:center;gap:4px;height:46px;flex:none;padding:0 10px}",
  ".bs-tbody{display:flex;flex-direction:column;padding:4px 6px}",
  ".bs-trow{display:flex;align-items:center;gap:14px;height:32px;padding:0 12px}",
  ".bs-tmin .bs-tbody{display:none}",
  ".bs-foot{display:flex;align-items:center;gap:14px;padding:0 6px}",
  ".bs-nav{display:none}",
  ".boot-sr{position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0)}",
  "@media (min-width:861px) and (max-width:1365px){.boot-shell{--bs-w1:256px;--bs-w3:308px}}",
  "@media (min-width:1800px){.boot-shell{--bs-w1:300px;--bs-w3:372px}}",
  "@media (max-width:860px){.boot-shell,.bs-tmin .boot-shell{grid-template-rows:52px minmax(0,1fr) 58px}"
    + ".bs-top{padding:0 8px;gap:6px}.bs-top .bs-pages,.bs-top .bs-cmd,.bs-top .bs-bal{display:none}"
    + ".bs-main{grid-template-columns:minmax(0,1fr);padding:0 8px 8px}.bs-c2,.bs-c3,.bs-split,.bs-term,.bs-foot{display:none}"
    + ".bs-nav{display:block;background:#18181b;border-top:1px solid rgba(255,255,255,.07)}}",
].join("");

/** 与 Workbench 的记录面板默认收起规则一致，在首帧前标到 <html> 上。 */
export const SHELL_SKELETON_SCRIPT = "try{var v=localStorage.getItem('arbitern.wb.term-min');if(v==null?innerHeight<900:v==='1')document.documentElement.classList.add('bs-tmin')}catch(e){}";
