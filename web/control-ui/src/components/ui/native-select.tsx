//! 兼容原生 option/FormData 调用方式的 Ant Design Select 适配层。
//! 它保持字段名和值不变，只替换选择器交互和视觉表现，不改变业务枚举。
import { Select } from "antd";
import {
  Children,
  isValidElement,
  useState,
  type ChangeEvent,
  type ComponentProps,
  type ReactElement,
  type ReactNode,
} from "react";

type NativeSelectProps = Omit<ComponentProps<"select">, "size"> & {
  popupContainer?: (trigger: HTMLElement) => HTMLElement;
};

export function NativeSelect({
  children,
  className,
  name,
  value,
  defaultValue,
  onChange,
  disabled,
  required,
  popupContainer,
  ...props
}: NativeSelectProps) {
  const initialValue = String(value ?? defaultValue ?? firstOptionValue(children) ?? "");
  const [internalValue, setInternalValue] = useState(initialValue);
  const selectedValue = value === undefined ? internalValue : String(value);
  const options = selectOptions(children);

  return (
    <span className={`antd-native-select${className ? ` ${className}` : ""}`}>
      {name ? <input type="hidden" name={name} value={selectedValue} /> : null}
      <Select
        data-slot="native-select"
        value={selectedValue}
        options={options}
        disabled={disabled}
        getPopupContainer={popupContainer}
        status={required && !selectedValue ? "error" : undefined}
        aria-label={props["aria-label"]}
        aria-labelledby={props["aria-labelledby"]}
        onChange={(nextValue) => {
          const next = String(nextValue);
          if (value === undefined) setInternalValue(next);
          onChange?.({ target: { value: next } } as ChangeEvent<HTMLSelectElement>);
        }}
      />
    </span>
  );
}

function firstOptionValue(children: NativeSelectProps["children"]): string | number | undefined {
  const first = Children.toArray(children).find((child) => isValidElement(child)
    && (child.type === "option" || child.type === "optgroup"));
  if (isValidElement<ComponentProps<"optgroup">>(first) && first.type === "optgroup") {
    return firstOptionValue(first.props.children);
  }
  const value = isValidElement<ComponentProps<"option">>(first) ? first.props.value : undefined;
  if (value === undefined || typeof value === "string" || typeof value === "number") return value;
  return value[0];
}

interface SelectOption {
  value?: string;
  label?: ReactNode;
  disabled?: boolean;
  options?: SelectOption[];
}

function selectOptions(children: NativeSelectProps["children"]): SelectOption[] {
  const result: SelectOption[] = [];
  Children.toArray(children).forEach((child) => {
    if (!isValidElement(child)) return;
    if (child.type === "option") {
      const option = child as ReactElement<ComponentProps<"option">>;
      result.push({
        value: String(option.props.value ?? ""),
        label: option.props.children,
        disabled: option.props.disabled,
      });
      return;
    }
    if (child.type === "optgroup") {
      const group = child as ReactElement<ComponentProps<"optgroup">>;
      result.push({
        label: group.props.label,
        options: selectOptions(group.props.children),
      });
    }
  });
  return result;
}
