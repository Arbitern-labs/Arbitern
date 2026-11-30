//! 控制台的 Ant Design 主题入口，统一业务组件的尺寸、颜色和语言环境。
//! 它只负责表现层上下文，不持有控制面状态，也不改变 API 或交易生命周期。
import { App as AntApp, ConfigProvider, theme } from "antd";
import type { ThemeConfig } from "antd";
import enUS from "antd/locale/en_US";
import zhCN from "antd/locale/zh_CN";
import type { ReactNode } from "react";
import { currentLanguage } from "../i18n";

const controlTheme: ThemeConfig = {
  algorithm: [theme.darkAlgorithm, theme.compactAlgorithm],
  token: {
    colorPrimary: "#3b82f6",
    colorInfo: "#3b82f6",
    colorSuccess: "#4ade80",
    colorWarning: "#fbbf24",
    colorError: "#f87171",
    colorBgBase: "#111214",
    colorBgContainer: "#191b1f",
    colorBgLayout: "#111214",
    colorBgElevated: "#202329",
    colorFillAlter: "#202329",
    colorText: "#e8eaed",
    colorTextSecondary: "#9ca3af",
    colorBorder: "#2c3038",
    colorBorderSecondary: "#2c3038",
    borderRadius: 6,
    borderRadiusLG: 8,
    controlHeight: 28,
    controlHeightSM: 24,
    fontFamily: "ui-sans-serif, -apple-system, BlinkMacSystemFont, 'Segoe UI', 'PingFang SC', 'Microsoft YaHei', sans-serif",
    fontSize: 11,
  },
  components: {
    Button: {
      fontWeight: 560,
      primaryShadow: "none",
    },
    Drawer: {
      colorBgElevated: "#202329",
    },
    Input: {
      activeShadow: "0 0 0 2px rgba(59, 130, 246, 0.25)",
    },
    Select: {
      activeBorderColor: "#3b82f6",
      activeOutlineColor: "rgba(59, 130, 246, 0.25)",
    },
    Segmented: {
      itemSelectedBg: "#202329",
    },
    // 开关表达启用/停用，使用主动作蓝；执行状态仍由 success/danger 等状态色表达。
    Switch: {
      colorPrimary: "#3b82f6",
      colorPrimaryHover: "#60a5fa",
    },
    Tabs: {
      horizontalItemGutter: 20,
    },
  },
};

export function AppTheme({ children }: { children: ReactNode }) {
  return (
    <ConfigProvider locale={currentLanguage() === "en" ? enUS : zhCN} theme={controlTheme}>
      <AntApp>{children}</AntApp>
    </ConfigProvider>
  );
}
