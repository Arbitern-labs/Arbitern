//! 控制台文本输入统一使用 Ant Design Input，并保留原生 input 的表单字段语义。
//! 本适配层不做校验和数据转换，错误处理仍归调用方所有。
import { Input as AntInput, type InputRef, type InputProps } from "antd";

export function Input(props: InputProps & { ref?: import("react").Ref<InputRef> }) {
  return <AntInput data-slot="input" {...props} />;
}
