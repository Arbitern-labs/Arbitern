//! 配置表单里的两个小构件，监控表单和策略表单共用。

import type { ReactNode } from "react";

/// 贴在输入框右侧的单位后缀。
///
/// 把 bps / 计价币从标签的括号里搬到输入框边上：标签变短、一排数字输入有了
/// 统一的视觉锚点，用户填数时也不用回头确认单位。
export function UnitField({ unit, children }: { unit: string; children: ReactNode }) {
  return (
    <span className="unit-field">
      {children}
      <i aria-hidden="true">{unit}</i>
    </span>
  );
}

/// 必填标记。哪些字段不填就提交不了，应该在填写前就看得见，而不是提交后才报错。
export function Req() {
  return <i className="field-required" aria-hidden="true">*</i>;
}
