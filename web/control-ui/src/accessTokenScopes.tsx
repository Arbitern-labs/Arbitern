import type { AccessTokenScope } from "./api/contracts";
import { ACCESS_TOKEN_SCOPE_VALUES } from "./api/contracts";
import { t } from "./i18n";

export const ACCESS_TOKEN_SCOPE_OPTIONS: ReadonlyArray<{
  value: AccessTokenScope;
  label: string;
  description: string;
}> = [
  { value: ACCESS_TOKEN_SCOPE_VALUES[0], label: t("行情读取（read:markets）"), description: t("读取实时市场行情。") },
  { value: ACCESS_TOKEN_SCOPE_VALUES[1], label: t("目录读取（read:catalog）"), description: t("读取市场与品种目录。") },
];

function scopeLabel(scope: AccessTokenScope): string {
  return ACCESS_TOKEN_SCOPE_OPTIONS.find((option) => option.value === scope)?.label ?? scope;
}

export function AccessTokenScopeSelector({
  scopes,
  onChange,
  disabled = false,
}: {
  scopes: readonly AccessTokenScope[];
  onChange: (scopes: AccessTokenScope[]) => void;
  disabled?: boolean;
}) {
  return (
    <div className="access-token-scope-selector" aria-label={t("令牌权限")}>
      {ACCESS_TOKEN_SCOPE_OPTIONS.map((option) => {
        const checked = scopes.includes(option.value);
        return (
          <label className="access-token-scope-option" key={option.value}>
            <input
              type="checkbox"
              checked={checked}
              disabled={disabled}
              onChange={() => onChange(checked ? scopes.filter((scope) => scope !== option.value) : [...scopes, option.value])}
            />
            <span><strong>{option.label}</strong><small>{option.description}</small></span>
          </label>
        );
      })}
    </div>
  );
}

export function AccessTokenScopeList({ scopes }: { scopes: readonly AccessTokenScope[] }) {
  return (
    <span className="access-token-scope-list">
      {scopes.map((scope) => <code key={scope} title={scope}>{scopeLabel(scope)}</code>)}
    </span>
  );
}
