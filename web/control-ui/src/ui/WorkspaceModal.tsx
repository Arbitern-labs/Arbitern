//! 工作区悬浮卡片。
//!
//! 策略表单、策略详情和监控详情共用居中卡片，关闭后返回当前 Tab。
//! 遮罩覆盖导航以免切页卸载未保存表单；只读详情允许点遮罩关闭，表单需明确取消。
//! 本组件只管理展示和关闭事件，不更改账户、策略状态或行情订阅。

import { Modal } from "antd";
import { X } from "@phosphor-icons/react/dist/csr/X";
import type { ReactNode } from "react";
import { t } from "../i18n";

export type WorkspaceModalSize = "form" | "strategy-form" | "strategy-window" | "wide";

const MODAL_WIDTH: Record<WorkspaceModalSize, string> = {
  form: "min(660px, calc(100vw - 48px))",
  "strategy-form": "min(560px, calc(100vw - 24px))",
  // 新工作台的策略窗口：左侧价差图 + 右侧沿用策略表单（表单样式与 strategy-form 相同）。
  "strategy-window": "min(1080px, calc(100vw - 48px))",
  wide: "min(1120px, calc(100vw - 48px))",
};

export function WorkspaceModal({
  open,
  size,
  label,
  onClose,
  children,
}: {
  open: boolean;
  size: WorkspaceModalSize;
  /// 无障碍名称；卡片自身的标题由内容区的 WorkspaceModalHeader 渲染。
  label: string;
  onClose: () => void;
  children: ReactNode;
}) {
  // 只读的详情允许点遮罩关闭；配置表单不允许——误点一次就丢掉填了一半的策略，
  // 代价远大于少一个关闭手势。表单仍可用 Esc、取消和右上角关闭退出。
  const maskClosable = size === "wide";
  return (
    <Modal
      open={open}
      onCancel={onClose}
      rootClassName={`workspace-modal workspace-modal--${size}${size === "strategy-window" ? " workspace-modal--strategy-form" : ""}`}
      width={MODAL_WIDTH[size]}
      centered
      footer={null}
      closable={false}
      mask={{ closable: maskClosable }}
      destroyOnHidden
      aria-label={label}
      styles={{ body: { padding: 0 } }}
    >
      {children}
    </Modal>
  );
}

/// 卡片头部：标题、副标题、右侧操作和关闭按钮共用一条基线。
export function WorkspaceModalHeader({
  title,
  subtitle,
  status,
  actions,
  onClose,
}: {
  title: ReactNode;
  subtitle?: ReactNode;
  status?: ReactNode;
  actions?: ReactNode;
  onClose: () => void;
}) {
  return (
    <header className="workspace-modal__head">
      <div className="workspace-modal__identity">
        <strong>{title}</strong>
        {subtitle ? <small>{subtitle}</small> : null}
      </div>
      {status ?? null}
      {actions ? <div className="workspace-modal__actions">{actions}</div> : null}
      <button type="button" className="workspace-modal__close" aria-label={t("关闭")} onClick={onClose}>
        <X size={15} />
      </button>
    </header>
  );
}
