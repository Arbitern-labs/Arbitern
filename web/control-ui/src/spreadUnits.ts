/** UI 以百分比为默认单位，API 与 Engine 继续以 bps 为规范单位。 */
export type SpreadInputUnit = "percent" | "bps";

const DECIMAL_PATTERN = /^([+-]?)(\d*)(?:\.(\d*))?(?:[eE]([+-]?\d+))?$/;

/** 用十进制字符串移动小数点，避免百分比换算经过浮点数后产生脏尾数。 */
export function shiftDecimal(value: string, places: number): string {
  const text = value.trim();
  if (text === "") return "";
  const match = DECIMAL_PATTERN.exec(text);
  if (!match || (!match[2] && !match[3])) return value;
  const exponent = Number(match[4] ?? 0);
  if (!Number.isSafeInteger(exponent) || Math.abs(exponent) > 100) return value;

  const coefficient = BigInt(`${match[2] || "0"}${match[3] || ""}`);
  if (coefficient === 0n) return "0";
  const digits = coefficient.toString();
  const scale = (match[3]?.length ?? 0) - exponent - places;
  let shifted: string;
  if (scale <= 0) {
    shifted = `${digits}${"0".repeat(-scale)}`;
  } else if (scale >= digits.length) {
    shifted = `0.${"0".repeat(scale - digits.length)}${digits}`;
  } else {
    shifted = `${digits.slice(0, digits.length - scale)}.${digits.slice(digits.length - scale)}`;
  }
  shifted = shifted.replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
  return match[1] === "-" ? `-${shifted}` : shifted;
}

export function spreadValueForDisplay(valueBps: string, unit: SpreadInputUnit): string {
  return valueBps === "" || unit === "bps" ? valueBps : shiftDecimal(valueBps, -2);
}

export function spreadValueToBps(value: string, unit: SpreadInputUnit): string {
  return value === "" || unit === "bps" ? value : shiftDecimal(value, 2);
}

/** 阶梯阈值和输入步进沿用十进制字符串，不引入浮点尾差。 */
export function addDecimal(first: string, second: string): string {
  const values = [first, second].map((value) => shiftDecimal(value, 0));
  if (values.some((value) => !/^-?\d+(?:\.\d+)?$/.test(value))) return "";
  const places = Math.max(...values.map((value) => value.split(".")[1]?.length ?? 0));
  const sum = values.reduce((total, value) => total + BigInt(shiftDecimal(value, places)), 0n);
  return shiftDecimal(sum.toString(), -places);
}

/** 两级阶梯的半额预算，保留输入金额的全部十进制精度。 */
export function halfDecimal(value: string): string {
  const normalized = shiftDecimal(value, 0);
  if (!/^\d+(?:\.\d+)?$/.test(normalized)) return "";
  const places = normalized.split(".")[1]?.length ?? 0;
  return shiftDecimal((BigInt(shiftDecimal(normalized, places)) * 5n).toString(), -places - 1);
}

/** 比较十进制金额而不转浮点数；未填完的第二个输入不覆盖已有下限。 */
export function maxDecimal(first: string, second: string): string {
  const left = shiftDecimal(first, 0);
  const right = shiftDecimal(second, 0);
  if (!/^-?\d+(?:\.\d+)?$/.test(right)) return first;
  const [li, lf = ""] = left.split(".");
  const [ri, rf = ""] = right.split(".");
  const scale = Math.max(lf.length, rf.length);
  return BigInt(li + lf.padEnd(scale, "0")) >= BigInt(ri + rf.padEnd(scale, "0")) ? first : second;
}
