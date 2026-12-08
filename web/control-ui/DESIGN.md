---
name: arbitern Control UI
description: A compact, dark-only trading workbench (A2): graphite canvas, soft rounded panels, amber reserved for the live spread.
colors:
  bg: "#0f0f11"
  panel: "#18181b"
  panel-2: "#212124"
  raise: "#2a2a2e"
  line: "rgba(255,255,255,.07)"
  line-2: "rgba(255,255,255,.12)"
  text: "#ededf0"
  text-2: "#b4b4bc"
  text-3: "#8e8e98"
  accent: "#f0b35b"
  accent-weak: "rgba(240,179,91,.12)"
  on-accent: "#1c1305"
  entry: "#7fb0ff"
  exit: "#b59cfa"
  exit-weak: "rgba(181,156,250,.14)"
  up: "#46c98d"
  up-weak: "rgba(70,201,141,.13)"
  down: "#f0676b"
  down-weak: "rgba(240,103,107,.13)"
  warn: "#ff9152"
  warn-weak: "rgba(255,145,82,.13)"
  skeleton: "rgba(255,255,255,.07)"
  qr-tile: "#ffffff"
---

# Design System: arbitern Control UI

## 新工作台（2026-10，方案 I，默认界面）

控制台只打开 `src/workbench` 的新工作台，不再提供旧控制台入口；新工作台复用旧控制台导出的面板组件，共用同一套 API、鉴权、控制流与 `hedgingModel` 派生规则。下文“Navigation”之后各节描述旧控制台，新工作台遵循以下规则：

- 页面与顶栏：品牌、「自选 / 机会 / 利润 / 设置」、居中的“搜索价差或命令”（⌘K 或 / 打开命令面板：价差、添加价差、切换页面与主题）、主题切换与“+ 添加价差”（快捷键 N）。自选为卡片墙；机会页按原型：上游推送的全部两腿组合整页表格（搜索、组合类型、成交额、交易所、只看未加入自选筛选，列排序，悬停时保持行序，只渲染可见行）与右侧详情抽屉（两腿盘口、加入前检查、加入自选 / 加入并设置规则），由内置机会插件显示，数据来自插件设置中已获授权的机会源，未配置时显示来源待配置；设置按原型为面向交易所的三栏页（全部交易所 / 每个账户 / 未添加交易所的添加表单，右栏为只读账户状态）。「系统」分组下全局风控、两步验证、插件、访问令牌、价差历史、导出与关于、公式资源各为一页，用设置页的 sItem / sGrp 样式，只有两栏不显示右侧账户状态；公式资源沿用原编辑器并映射到工作台主题。
- 利润页（`ProfitPage` + `profitModel` + `ProfitCurve`）：读取全部回合分页（去重，30 秒或手动刷新），只计已结算回合，净收益沿用 `profit-display` 口径（价差盈亏 + 手续费 + 资金费），按结算时间归入北京时间日期，计价币分开；缺账目 / 计价币 / 结算时间的回合不补零，单独标“缺数未计入”，进行中回合只计数。区间 7 天 / 30 天 / 本月 / 全部（默认全部），曲线从区间首日 0 起累计。左栏为区间净收益大字与累计曲线（lightweight-charts 基线面积图，0 以上涨色、以下跌色，叠加每日净收益柱；曲线按等距时间格重采样，5 分钟到 1 天取点数不超过 800 的一档，使横轴与真实时间成比例），光标在曲线上移动或悬停回合流水时大字回放到该时刻；其下为回合流水（结算时间、价差、两腿、持有时长、价差盈亏 / 手续费 / 资金费 / 净收益，点价差名打开详情，已删除价差不可点）。右栏为收益构成瀑布、统计（胜率、单回合均值、最佳单日、最大回撤、最好 / 最差回合）、最近 16 周每日收益日历（点一天筛选流水）与价差贡献榜（点一行只看该价差，全页联动）。只读显示，不是账本，也不参与下单。
- 卡片操作按原型：右键或标题“⋯”打开菜单（编辑规则 / 设置规则、暂停 / 启用规则、复制品种代码、平掉全部仓位、从自选移除）；平仓与移除走居中二次确认弹窗，不用浏览器 confirm。方向键切换相邻卡片，数字 1–6 切换底部标签；“需处理”让对应卡片闪一下。行情过期（一腿超过 2 秒没有新盘口）只把价差数值置灰，不显示文字状态。卡片大字价差下单独一行显示入 / 出设置值。详情标题为“交易所:原生品种 ⧉”与比值 / 状态 / 单回合 / 异币 / 同所 / 计价不同标记，其下为提示行（执行异常、两腿数量不一致可补齐 / 减掉、平仓等待确认、缺少钱包可去添加）。
- 价差图使用 TradingView lightweight-charts：回看范围与周期始终各有一个选中，默认 1d · 5m；本地点与估算点在同一条线上，估算段画虚线。历史在来源 / 周期 / 回看范围变化时加载一次，实时中位价只更新当前周期的点或追加新周期，不整图重建；缩放、平移、十字光标由库提供；主题切换只改颜色。入场 / 出场线为价格线，靠近时暂停平移缩放并可拖动（结果为草稿）；区间底色与纵轴包含阈值线由自定义 primitive 完成。图上 TradingView logo 关闭，按 Apache-2.0 NOTICE 在设置 → 系统设置底部保留署名与链接。
- 视觉（A2，2026-12 起为准）：令牌见本文件开头 `colors`，定义在 `workbench.css` 的 `.wb` 与 `proto.css` 的 `.wbp[data-theme=dark]`；只做深色，不提供浅色主题或切换。炭黑底、圆角 14px 面板、无硬网格线；琥珀色 `accent` 只表示当前价差（图表主线、当前值、图例），按钮与选中态用中性色；绿 / 红只表示多空与正负。功能文字不小于 11px，正文对比度不低于 4.5:1（Impeccable 审查后定为底线）。加载一律用预留空间的骨架图，不出现“正在读取”类文字；启动骨架与工作台骨架同一几何（`src/ui/shellSkeletonHtml.ts`）。访问门（初始化、绑定、登录、语言）用 `src/auth` 的外壳，同一套令牌。
- 卡片墙：不分类、位置固定，顺序由拖动或“整理一次”（按距触发 / 本回合 / 名义价值）决定并存于本浏览器，行情变化不自动重排；顶部汇总条为组数、运行、有持仓、需处理、名义合计、本回合合计、最接近触发；标准 / 紧凑两种密度。卡片包括有规则的策略和只看行情的价差（后端监控组合，虚线边框、“只看行情”标记、没有开关与仓位）；两腿与某条策略相同的监控组合只显示策略卡片。
- 卡片：上半部为中位价差（开 / 平可成交价差的平均，只用于显示）、一句话状态与入 / 出线；中部为 A / B 两腿对照（持仓、名义、各腿资金费率与结算周期，现货显示不适用）；下部为本回合、成交价差、强平距离、规模上限；底部一键开仓 / 清仓。缺失、过期与不适用一律显示 `--`，不补零。
- 一键开仓：只通过更新接口临时改写入场 / 出场阈值（下调 10 个百分点，边界写 −9.9999% / −10%）并清空梯度与开始时间，由常规行情触发流程分批开到规模上限；不新增下单路径。进入前的设置存于本浏览器，可“恢复原设置”。比值策略暂不支持。一键清仓调用已有人工全平命令。界面只显示状态，不展示改写后的阈值。确认面板从卡片底部上滑覆盖，确认键与触发键分处两侧，弹出 0.4 秒内点击无效，5 秒自动取消，Esc 取消。
- 详情：选中卡片后三栏（卡片区锁定卡片宽度、按整列吸附，可拖动分隔条改列数 / 中栏 / 右栏 300px）。中栏为价差图（中位线、入出区、梯度各档、建 / 平成交标记，入场 / 出场线可拖动生成草稿）与两腿行情表（交易所 · 产品、原生品种、买一、卖一、计价、资金费率、周期、下次结算、钱包）；右栏自上而下为本回合条（盈亏大字在最上，持仓，以及名义价值、强平距离、浮盈、资金费、手续费；空仓时只保留真正有值的行）、价差一览（主数字是中位价差，标签只写「价差」，悬停提示“中间价”；入场 / 出场价差与各自的线、距触发、资金费率差只用小字跟在下面）、策略摘要（运行开关、入出线大号数字、关键参数表、已启用高级项标签含单回合、草稿保存条、平仓）与本回合成交 / 资金费记录；这两块放在右栏是为了把中栏整块留给价差图，窄屏（≤860px）右栏隐藏时它们回到中栏顶部。只看行情的价差详情只有行情与“设置规则 / 从自选移除”，报价同样在右栏。Esc 收起。
- 策略窗口（新建规则 / 编辑策略共用）：按原型 `prototype-i.html` 的「策略设置」窗口实现（`StrategyWindow` + `ruleDraft`）。左侧价差图画出草稿的入场 / 出场线与梯度各档并可拖线，下方为按当前盘口的预览（距入场 / 出场、还能开几批、交易所最低、本次改动 旧 → 新）；右侧按「常用 / 风控 / 执行 / 调仓与提醒 / 仓位」分页，有错误的标签标红点；底部撤销 / 保存（新建为取消 / 创建规则，新规则默认暂停），有未保存修改时关闭先询问。字段按原型，回归比例即原型的基准值 R（后端只有一个回归值），显示倍数与名称不提供；单回合对应后端 `stop_after_round`。仓位梯度两边都至少一档，已保存的单边梯度打开时补齐等价的一档并列入“本次改动”。校验按原型（含入场 / 出场至少相差 0.2%、单笔上限不超过规模上限）。运行开关即时生效。样式直接复用原型类名：`scripts/scope-prototype-css.cjs` 把原型样式限定在 `.wbp` 作用域生成 `src/workbench/proto.css`，只作用于用原型类名的部件（顶栏、策略窗口、添加价差、命令面板、设置页、底部面板、状态栏）。
- 价差图（详情、只看行情的详情、策略窗口共用）：上方为回看范围（1h / 3h / 6h / 1d / 3d，选中后自动配周期，再点一次取消）与聚合周期（1m–1d）；不选范围时与原型一致显示最近 160 根。数据以本地价差历史（两腿盘口算出的可成交价差，`view=line`）为主；最近 3 天内本地缺数据的周期由 `historyFill` 用交易所 1 分钟成交线估算补上，画成淡虚线并标注“按交易所成交价估算，非可成交价差”。估算来源是可替换的 `FallbackSource`，以后接入机会服务器时只换来源。比值策略的曲线换算成与入场 / 出场线同一口径（有回归比例时为偏离 %，否则为原始比值 A/B，由中位价差 m 按 A/B =（2 − m）/（2 + m）换算），线可拖动。卡片、报价条与预览中的比值和价差默认 2 位小数（原始比值小于 1 时保留 4 位有效数字）。策略窗口有未保存修改时关闭会弹出居中确认框，列出将丢弃的改动。
- 添加价差：按原型的两腿各自选择（交易所、产品、原生品种，可跨交易所、跨产品、异币），列出加入前检查与开平依据；“加入自选，只看行情”创建后端监控组合，“加入并设置规则”随后打开策略窗口。底部面板：持仓 / 订单 / 成交 / 资金费 / 回合 / 日志（带数量，订单读取 `/hedgings/{id}/orders`），可勾“只看当前价差”、可最小化；状态栏为各交易所下单延迟、权益合计、今日净收益、最高风险（账户维持保证金率）与 UTC 时间。设置页的“更换”API 密钥先验证新密钥仍是同一账户再替换。
- 本地开发可用 `ARBITERN_MOCK=1` 启动 Vite，使用 `mock/devMock.ts` 的进程内模拟控制 API；仅开发服务器生效，不进入生产构建。

## Direction

A compact trading workspace on a dark graphite canvas with soft rounded panels, neutral primary actions (amber is reserved for the live spread) and explicit state labels. The supplied reference informs navigation and density, not new order behaviour.

Use the existing Ant Design compact theme, AG Grid tables, shadcn Chart/Recharts price/spread plots and ECharts fact-count chart. Only the chart container and tooltip use shadcn composition, styled with existing console tokens; do not replace the base controls with a second component system.

## Navigation and page ownership

The top bar contains the brand, seven tabs and connection/settings shortcuts. Default to 交易; the URL hash records the selected page and supports reload and browser back/forward. Tabs support arrow keys, Home and End. Render one tab panel at a time; page-level reads end on unmount. The global control WebSocket and buy-fill notifications remain outside the pages.

| Tab | Contents |
|---|---|
| 交易 | Strategy search/state filters, responsive strategy cards, existing detail and create/edit modals |
| 监控 | Public monitored pairs, current A/B prices and depth, spread/history detail, prefill strategy |
| 利润 | Today’s settled profit, month/all-time cumulative trend, date/status/currency filters, paginated rounds and existing accounting details |
| 交易所 | Position overview and API accounts, discovery/configuration, balances and connection diagnostics |
| 事件 | Immutable fact filters, table and record detail |
| 设置 | Formula resources, fact counts, notifications, TOTP, access tokens, spread history management and snapshot export |
| 日志 | Existing level/event/trace filters and records; Store debug shortcut remains global |

The profit page uses existing Episode accounting. Strategy cards and the detail footer open the same list scoped by Hedging ID; users can return to trading or clear the scope. Each row has an explicit detail action. The detail uses a compact toolbar and a single horizontal summary for net profit, realized PnL, fees and funding. A two-row accounting table compares the long and short legs across all eight existing metrics; each leg is a row, with the identity column sticky during horizontal scrolling on narrow screens. Start/end times and loaded fact counts share a compact metadata line, IDs are expandable, and the fact table appears immediately after accounting. Adjustments remain available in a collapsed section after the facts. Preserve paired entry/exit averages, buy/sell fills and every original value. Non-Closed rounds remain provisional and missing values remain unknown. The reference layout places a compact daily total to the left of a wide green area/line trend, above a navy record table. Read all Episode pages before publishing summary values; deduplicate by round ID, refresh after 30 seconds or manually, and cancel reads on unmount. Summary statistics use only Closed rounds, grouped by close time in Asia/Shanghai, and reuse the existing net-profit projection (including fees and funding exactly once). Month mode resets the daily cumulative curve at the start of the current month; all-time mode begins with the first settlement. Currency selection keeps unlike quote assets separate. Episode quoteAsset comes from the durable pair catalog independently of live trading metadata; unsubscribed historical pairs retain their profit currency. Only an older server that omits this field falls back to matching nested Pair quotes. Missing accounting or ambiguous currency/time stays unknown; failed reads hide totals and label retained rows as previous data. Table date/state filters do not redefine headline totals. Records use coin, profit, exchanges, start/settlement time, accounting notes and a pinned detail action, with local 20/50/100-row pagination. Client history aggregation is appropriate for the current small ledger; move this read projection server-side if history size makes it slow. This is a display projection, not an additional accounting ledger or execution input. Borrowing, DEX configuration and reference-only actions are not part of this layout migration.

## Layout and density

- Desktop: 52px top bar, full-width current page, shared order-request latency footer. It shows the latest real submit-order call duration for eight physical Venues; Gate CrossEx samples are merged into Gate's latest sample. It refreshes the local in-memory snapshot every 5 seconds, excludes leverage preparation and later order confirmation, and is not fill latency.
- Main content uses 20px/24px vertical/horizontal gutters. Trading uses 12px vertical gutters and combines its title, search, filters and add action in one desktop toolbar; under 900px, search/filters move to the second row.
- Trading uses an auto-fill grid with a 260px minimum width and 8px gaps; monitoring retains its existing 320px desktop minimum and mobile layout. The outer card grid track uses minmax(0, 1fr), and the inner card has min-width: 0 so long content cannot expand behind a clipping parent.
- Strategy cards follow the supplied reference: #141414 surface, thin border, 8px corners, a compact status/name/action header, amber exchange badges with current entry/exit spreads aligned right. Titles use 12px and primary values 10px with a 1.35 line height; exchange rows and MMR/ADL also use 10px. Keep this exact main-row order: position value, combined unrealized PnL, entry/exit conditions, realized entry/exit spreads, average entry prices, position quantities, combined position limit, automatic order sizing, premium index, funding rates, funding periods, settlement countdowns, position MMR, ADL. The sizing row says “自动盘口” and explains that live BBO, exchange minimums and quantity steps determine each order; there are no hand-entered single-order limits. Each metric has its own row. Value cells contain numbers only: move units to labels and supplementary text to tooltips. Funding periods have a separate hours-labelled row; quantities have no coin suffix. Missing, stale and inapplicable values render -- while confirmed zero stays 0. Preserve original risk scales and reasons in tooltips. Keep liquidation price/distance, account risk and leverage in the existing top-right information popover, followed by explanations; constrain the popover height and allow scrolling. Footer actions are open, close, trading rounds. Preserve missing/stale states and actual direction in venue tooltips and accessible labels; direction warnings stay visible. Verify tools and actual text fragments against the outer visible card border, including narrow layouts and 110% zoom; checking only the inner card scrollWidth misses a card expanded behind its parent.
- Header actions retain local pinning, edit, confirmed delete and data help. The footer retains round history, disabled manual open and confirmed close. Amount pencils open the existing draft; the visual reference does not introduce new quick-write commands. ADL is displayed as a percentage of its native maximum rank (0–4 divided by 4; 1–5 divided by 5) or as fraction × 100; retain the native value in the tooltip and never label it liquidation probability. ADL values keep the percent suffix. The header has a green-on/red-off switch using the existing state update flow, with its status label including reduce-only. Respect reduced-motion preferences. Live open/close values use at most six decimals without changing saved thresholds.
- Exchange position overview and account cards use the same account-state reads; do not add a second polling loop for the overview.
- Monitoring cards keep the identity/freshness status and gross spread in the header, followed by labelled A/B price/depth rows, direction/update age and the detail entry. Do not copy the strategy summary band or show an opening threshold/signal: the monitor's recording threshold is not a trading condition. Keep full instrument/venue/market identities in tooltips and the accessible button name. The whole card remains one keyboard-accessible detail button with explicit stale-data styling; heights follow content, not the strategy card's height.
- Tables fill their available page area. Shared grid cells vertically center their contents within the actual row height, including single-line fact details; compact line spacing must not push text upward. Long tables may scroll internally; the page itself must not overflow horizontally.
- Under 700px, the header becomes two rows: brand/status followed by horizontally scrollable tabs. Strategy cards use one column; monitoring cards use an auto-fill grid with a 280px minimum and 8px gaps (two columns at 631px, one at 390px). Monitoring cards at most 360px wide separate the pair identity/status from the spread; price/depth columns retain their widths and full identities remain accessible. There is no separate bottom navigation.
- Settings groups keep their intrinsic content height; the workspace page owns vertical scrolling. Never shrink the settings list to fit the viewport and clip its rows, including on short mobile screens.

## Forms and details

Use the shared centered modal for strategy create/edit/detail and monitoring create/edit/detail. The full-screen scrim covers navigation so an accidental tab click cannot unmount an unsaved edit. Only read-only details close on a scrim click; forms use Cancel, Escape or the close button. Form bodies may scroll and actions remain reachable. Strategy details use a desktop overview: a compact identity header, both legs, and three metric groups above the chart. Show current entry/exit values prominently, keep both thresholds, the position limit, automatic BBO sizing, slippage and target/actual positions visible, and place rule help beside the thresholds. A/B price plots share the upper row and the spread spans the row below; the chart fills the remaining height in a modal up to 700px tall. Switch between price history and adjustments in the same area; keep the state, round history, close, edit and delete actions in the fixed footer. Desktop overview content fits without scrolling at 1366×900 and 1280×800, including 110% zoom. At widths up to 820px, let the strategy dialog follow its content height, capped by the viewport; do not reserve a minimum analysis height. Narrow screens stack content and retain vertical scrolling when needed rather than clipping information. Monitoring charts keep their existing layout.

On narrow or short screens, monitoring details scroll vertically with a sticky header/footer; keep the three-pane history plot 340px tall instead of squeezing its axes and tooltips into the remaining height.

Strategy create/edit share one compact form in a 560px responsive modal. Cancel and submit remain in the fixed top header. Use a 12px title, 11px labels and text inputs, and 28px text controls. Each field has a 76px label column and its control on the same row; long labels wrap. Coin, name, status, type, entry/exit thresholds and each amount have separate rows. Type buttons split the short code into coloured letter blocks: S green, F gold and R purple, with white letters and a blue outline for the selected type. Keep the full name in a tooltip and accessible label. A/B exchange/accounts and independent leverage remain paired on desktop and stack on narrow screens; remove nested panel backgrounds and excess padding. The body scrolls on short screens. Use an enable switch, with the existing reduce-only option kept separately in edit mode. Help stays collapsed unless requested.

Keep a 6px gap between form sections, including type/status and spread units. Generic text-input sizing and disabled opacity must exclude checkbox, radio and hidden inputs so Ant Design retains a single correctly aligned checkbox in every state.

The coin search narrows both exchange selectors; each selector retains the exact native instrument and can search a different coin. Editing can change coins, types and accounts, or swap A/B, without writing until Save. Identity changes are submitted as one atomic update: the backend checks both old and new pairs are flat with no pending intents, clears the old target and preserves the stable strategy ID. Cancel discards the draft; a rejected save keeps it open.

Catalog product kinds come from the backend's captured market type, not symbol-name guesses. Apply kind filtering before server pagination; changing a strategy type clears incompatible draft legs and their account/leverage selection. A unique eligible account is selected automatically. Name generation follows selected coins/type until manually edited. Spread controls default to percent, preserve optional bps and add +/- buttons to single thresholds. Only contract legs show independent integer leverage. Ordinary position limits cap each leg; ratio strategies use the larger-leg amount convention. The exchange paired minimum is queried once per selected pair and each order is sized from live BBO, minimums, steps and balance. Existing slippage remains available.

Place each ordinary ladder directly under its opening or closing spread heading, beside the existing disable and gradient toggles. New SF/FF/FS/SS forms show two stages on each side. Number rows in display order and show the direction: opening thresholds and cumulative maximum holdings increase; closing thresholds and retained minimum holdings decrease. Seed opening amounts at half/full of the position limit and closing amounts at half/zero, using exact decimal strings; manual edits stop that amount from following later limit changes. Start thresholds at the existing opening/closing values and advance the second stage by their gap. Provide append, insert-at-top and remove actions; on narrow screens, place each amount below its threshold without horizontal overflow. Editing and copying preserve saved sides and rows. Disabling a gradient reveals its single threshold. Submit ordinary thresholds in bps and retain the existing 500-row limit per side.

## Type, colour and feedback

Use Geist with CJK fallbacks, compact 11–14px text (never below 11px for functional text) and tabular numerals. Identity and labels must remain readable on dark surfaces; long identifiers may truncate only where a full accessible label or detail is available.

(Legacy console section; the A2 workbench rules above take precedence.) Neutral light fills mark primary actions; amber marks only the live spread. Green/red identify explicit status or long/short roles, never an invented prediction of profit. Keep text labels alongside colours. A/B chart lines remain blue/orange; the spread is a teal straight-segment line, not candles. The three panes share a time axis, linked hover and a bottom range brush. Each period uses its final price/spread sample; missing samples stay blank, with no zero-fill or interpolation across missing periods. Full names and latest values remain in the header legend; hover shows timestamp and value. Charts and grids use matching dark backgrounds and readable axes.

Loading, missing data, stale quotes, disconnected APIs and per-account failures remain distinct. Do not substitute sample values or show a failed read as a zero balance. Preserve buy-fill notification deduplication, optional browser permissions and the existing diagnostic access boundaries.

2026-09-14 参考图重排：交易卡片采用独立的逐行排版，取代此前的大数字区块。监控卡片布局保持原规则。

## FR form units

Keep FR alongside the existing strategy type choices. Both legs select contracts independently. Use the following form order: optional “回归值（归零点）”, “开仓汇率” and “清仓汇率” with inline disable toggles, position limit, leverage, exchanges, and single-order amounts. Hide the A/B position value ratio from the primary form: new cards use 1 and saved values remain intact. Use ratios with sufficient decimal precision when regression is blank, otherwise show regression percentages. Display multipliers scale both ratios and the regression value without rewriting the raw thresholds. Cards and details use the same display convention. FR keeps this single-threshold form layout. Reuse the existing compact form and card layout.
SR retains its optional ladder with raw A/B ratio submission, regression-percent display and larger-leg amount units. Preserve decimal strings and at most 500 rows per side; an empty side uses its base threshold.

交易模式（2026-09-16）：新建与编辑策略共用原生单选组，直接展示标准/抢单/慢速，默认标准，编辑回填已保存模式；支持键盘选择，卡片以紧凑文字标记模式。说明只解释机会等待与盘口时效，不把抢单描述为切换市价单。滑点高级项继续独立设置。
