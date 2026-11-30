//! 复制文本：优先用剪贴板接口；页面不是安全上下文（如 http + IP 访问）时浏览器不提供该接口，
//! 退回到隐藏文本框 + execCommand("copy")。返回是否复制成功，由调用方提示；不负责界面提示本身。
export async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && window.isSecureContext) { await navigator.clipboard.writeText(text); return true; }
  } catch { /* 权限被拒时走下面的兼容方式 */ }
  const area = document.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.cssText = "position:fixed;top:0;left:0;opacity:0;pointer-events:none";
  document.body.appendChild(area);
  area.select();
  try { return document.execCommand("copy"); } catch { return false; } finally { area.remove(); }
}
