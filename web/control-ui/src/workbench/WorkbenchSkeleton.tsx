// 工作台首次读取策略时的骨架：与实际三栏（自选列表 · 详情与图表 · 策略规则）同一网格，数据到了原位替换。
import { Sk, SkGroup } from "../ui/Skeleton";
import { t } from "../i18n";

export function WorkbenchSkeleton() {
  return <>
    <aside className="pane watch wb-sk-pane" aria-hidden="true">
      <div className="wb-sk-head"><Sk w={60} h={12} /><Sk w={120} h={22} r={6} /></div>
      <Sk w="100%" h={84} r={8} />
      <div className="wb-sk-head"><Sk w={150} h={22} r={11} /></div>
      {Array.from({ length: 6 }, (_, i) => (
        <div key={i} className="wb-sk-row" style={{ opacity: 1 - i * 0.12 }}>
          <Sk w={28} h={28} r={14} />
          <span className="wb-sk-col"><Sk w="40%" h={11} /><Sk w="70%" h={9} /></span>
          <Sk w={52} h={12} />
        </div>
      ))}
    </aside>
    <SkGroup label={t("正在读取策略")} className="a2c wb-sk-pane">
      <div className="wb-sk-head"><Sk w={36} h={36} r={18} /><span className="wb-sk-col"><Sk w={90} h={16} /><Sk w={140} h={10} /></span></div>
      <Sk w="100%" h={92} r={8} />
      <div className="wb-sk-head"><Sk w={260} h={24} r={6} /></div>
      <Sk w="100%" h="100%" r={8} style={{ flex: 1, minHeight: 200 }} />
    </SkGroup>
    <aside className="a2-side wb-sk-pane" aria-hidden="true">
      <div className="wb-sk-head"><Sk w={90} h={14} /><Sk w={56} h={20} r={10} /></div>
      <Sk w="100%" h={110} r={8} />
      {Array.from({ length: 5 }, (_, i) => <div key={i} className="wb-sk-row"><Sk w="35%" h={10} /><Sk w="30%" h={10} /></div>)}
      <Sk w="100%" h={36} r={8} style={{ marginTop: "auto" }} />
    </aside>
  </>;
}
