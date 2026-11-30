//! 兼容现有业务组件调用方式的 Ant Design Button 适配层。
//! 它只映射视觉变体和紧凑尺寸，不改变按钮事件、禁用条件或表单提交语义。
import { Button as AntButton, type ButtonProps as AntButtonProps } from "antd";
import { forwardRef } from "react";

type ControlVariant = "default" | "destructive" | "outline" | "secondary" | "ghost" | "link";
type ControlSize = "default" | "sm" | "lg" | "icon" | "icon-sm";

export interface ButtonProps extends Omit<AntButtonProps, "size" | "variant" | "type" | "htmlType"> {
  variant?: ControlVariant;
  size?: ControlSize;
  type?: "button" | "submit" | "reset";
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button({
  variant = "default",
  size = "default",
  type = "button",
  children,
  ...props
}, ref) {
  const iconOnly = size === "icon" || size === "icon-sm";
  return (
    <AntButton
      ref={ref}
      data-slot="button"
      type={variant === "default" ? "primary" : variant === "ghost" ? "text" : variant === "link" ? "link" : "default"}
      htmlType={type}
      danger={variant === "destructive"}
      size={size === "sm" || size === "icon-sm" ? "small" : size === "lg" ? "large" : "middle"}
      shape={iconOnly ? "default" : undefined}
      {...props}
    >
      {children}
    </AntButton>
  );
});
