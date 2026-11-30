//! 多行文本输入统一使用 Ant Design TextArea，保留公式和通知表单的原生字段语义。
//! 它不解析公式、不保存资源，也不改变调用方的提交顺序。
import { Input } from "antd";
import type { TextAreaProps } from "antd/es/input/TextArea";

export function Textarea(props: TextAreaProps) {
  return <Input.TextArea data-slot="textarea" {...props} />;
}
