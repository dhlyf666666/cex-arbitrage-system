// ============================================================================
// ArbitrageOS v4.0 — Standalone Read-Only Observation Desk (apps/desk-web)
// Connects EXCLUSIVELY to standalone arb-desk-api (:8081). Zero Admin/Write Code.
// ============================================================================

const _runtimeCfg = (typeof window !== 'undefined' && window.__ARB_DESK_CONFIG__) ? window.__ARB_DESK_CONFIG__ : {};
const _searchParams = new URLSearchParams(window.location.search);
if (_searchParams.get('desk_api')) {
    localStorage.setItem('arb_v4_desk_api_origin', _searchParams.get('desk_api').replace(/\/+$/, ''));
}

function computeDefaultDeskApiOrigin() {
    const saved = localStorage.getItem('arb_v4_desk_api_origin');
    if (saved) return saved.replace(/\/+$/, '');
    if (_runtimeCfg.deskApiBase) return String(_runtimeCfg.deskApiBase).replace(/\/+$/, '');
    if (window.location.port === '8081') return window.location.origin;
    return `${window.location.protocol}//${window.location.hostname || '127.0.0.1'}:8081`;
}

const DESK_SESSION_STORAGE_KEY = 'arb_v4_desk_session_token';
let deskApiOrigin = computeDefaultDeskApiOrigin();
let sessionToken = localStorage.getItem(DESK_SESSION_STORAGE_KEY) || '';
let currentUser = null;

let currentView = 'desk-overview';
const _urlLang = _searchParams.get('lang');
if (_urlLang === 'en' || _urlLang === 'zh') {
    localStorage.setItem('arb_lang', _urlLang);
}
let currentLang = (_urlLang === 'en' || _urlLang === 'zh') ? _urlLang : (localStorage.getItem('arb_lang') || 'zh');
let adminDarkTheme = localStorage.getItem('arb_desk_dark') === 'true';
let latestState = null;
let wsConnected = false;
let activeWs = null;
let wsReconnectTimer = null;
let activeGuideArch = 'spatial_taker_taker';
let activeGuideCustomTitle = null;
let oppFilterType = 'all';
let bookFilterType = 'all';
let execFilterType = 'all';
let attrDimFilter = 'all';

function isEn() {
    return currentLang === 'en';
}

function t(zh, en) {
    return currentLang === 'en' ? en : zh;
}

function formatHostShort(originUrl) {
    try {
        return new URL(originUrl).host;
    } catch (_) {
        return originUrl;
    }
}

function updateApiOriginBadge() {
    const hostShort = formatHostShort(deskApiOrigin);
    const badge = document.getElementById('badge-api-origin');
    if (badge) badge.textContent = `Desk-API: ${hostShort}`;
    const loginLbl = document.getElementById('login-api-label');
    if (loginLbl) loginLbl.textContent = hostShort;
    const metricsLink = document.getElementById('link-metrics');
    if (metricsLink) metricsLink.href = `${deskApiOrigin}/metrics`;
}

function configureDeskApiPrompt() {
    const input = window.prompt(
        t(
            '配置独立只读后端 arb-desk-api 地址（输入 reset 恢复默认 :8081）：',
            'Configure standalone read-only arb-desk-api URL (enter "reset" for default :8081):'
        ),
        deskApiOrigin
    );
    if (!input) return;
    const trimmed = input.trim();
    if (trimmed.toLowerCase() === 'reset') {
        localStorage.removeItem('arb_v4_desk_api_origin');
    } else {
        localStorage.setItem('arb_v4_desk_api_origin', trimmed.replace(/\/+$/, ''));
    }
    deskApiOrigin = computeDefaultDeskApiOrigin();
    updateApiOriginBadge();
    if (activeWs) {
        try { activeWs.close(); } catch (_) {}
    }
    if (sessionToken) {
        bootstrapDeskSession();
    }
}

const DESK_PAGE_META = {
    'desk-overview': {
        path: '实时观测端 / 总览与机会 / 实时收益总览',
        title: '实时收益总览',
        desc: '集中查看总资产受保护净值、扣除手续费后的累计落袋净利润、正在运行的套利策略与最新赚钱信号。'
    },
    'desk-opportunities': {
        path: '实时观测端 / 总览与机会 / 实时套利机会',
        title: '实时套利机会中心',
        desc: '展示系统自动扣除双边手续费与盘口深度滑点后仍能净赚钱的实时信号，支持按套利类型与币种筛选。'
    },
    'desk-market': {
        path: '实时观测端 / 行情与连接 / 实时盘口与费率',
        title: '实时盘口与资金费率对比',
        desc: '对比各交易所现货与永续合约的实时买卖盘口深度，并高亮年化超过 25% 的期现吃资金费率机会。'
    },
    'desk-ws': {
        path: '实时观测端 / 行情与连接 / 行情连接与流量',
        title: '行情连接分片与自动省流监控',
        desc: '监控各交易所 WebSocket 实时连接负载，系统会自动退订未启用币对以节省带宽并防交易所封禁 IP。'
    },
    'desk-derivatives': {
        path: '实时观测端 / 持仓与成交 / 期现对冲持仓',
        title: '期现对冲收息持仓监控',
        desc: '实时跟踪「买现货 + 空等量合约」仓位的强平安全距离、ADL 减仓队列灯号与已结算的资金费利息。'
    },
    'desk-oms': {
        path: '实时观测端 / 持仓与成交 / 成交记录与碎币',
        title: '历史成交对账与零散碎币归集',
        desc: '按成交状态筛选历史交易与单边异常自动平仓明细，支持导出 CSV 对账单及一键将碎币换回 USDT。'
    },
    'desk-waterfall': {
        path: '实时观测端 / 收益与安全 / 收益构成分析',
        title: '收益与成本构成账单分析',
        desc: '清晰拆解毛差价、资金费、挂单返佣等收入来源与手续费、滑点损耗，并统计 50 毫秒差价存活率。'
    },
    'desk-shields': {
        path: '实时观测端 / 收益与安全 / 安全保护与告警',
        title: '极端行情安全保护盾与告警中心',
        desc: '全天候监控暂停充提假差价陷阱、稳定币暴跌脱锚与单所故障自动隔离状态，查阅风控自动拒单原因。'
    },
    'desk-fleet': {
        path: '实时观测端 / 收益与安全 / 执行节点集群拓扑',
        title: 'v3.0 分布式执行节点集群拓扑与租约监控',
        desc: '通过只读 Desk-API 实时监控各机房 arb-worker 执行节点心跳、交易所 RTT 延迟、防脑裂租约 Epoch、切分敞口配额与自动故障漂移流水。'
    },
    'desk-cluster': {
        path: '实时观测端 / 收益与安全 / 单节点分片与并发',
        title: '单节点内部多核分片与高并发实时负载监控',
        desc: '实时观测节点内四大解耦运行平面、O(1) 币对倒排索引裁剪率、洪峰背压旧行情合并数、单策略崩溃沙箱与异步 WAL 落盘流水线。'
    },
};

const DESK_PAGE_META_EN = {
    'desk-overview': {
        path: 'Observation Desk / Overview & Signals / PnL Overview',
        title: 'Real-Time PnL Overview',
        desc: 'Unified view of Protected Total NAV, net realized profit after dual-leg fees, active strategy instances, and live executable arbitrage signals.'
    },
    'desk-opportunities': {
        path: 'Observation Desk / Overview & Signals / Live Opportunities',
        title: 'Live Arbitrage Opportunities',
        desc: 'Real-time profitable signals after deducting dual-leg exchange fees and L2 orderbook slippage, filterable by strategy archetype and pair.'
    },
    'desk-market': {
        path: 'Observation Desk / Market & Feeds / Orderbooks & Funding',
        title: 'Multi-Exchange Orderbooks & Funding Rates',
        desc: 'Compare live Spot & Perpetual orderbook depth across Binance, OKX, and Bybit, highlighting Cash & Carry yields above 25% APR.'
    },
    'desk-ws': {
        path: 'Observation Desk / Market & Feeds / WS Connections',
        title: 'WebSocket Shards & Bandwidth Governor',
        desc: 'Monitor per-exchange WebSocket connection shards; idle pairs are automatically unsubscribed to save bandwidth and prevent IP bans.'
    },
    'desk-derivatives': {
        path: 'Observation Desk / Positions & Trades / Hedged Positions',
        title: 'Delta-Neutral Hedged Positions',
        desc: 'Track Long-Spot + Short-1x-Perp positions, liquidation safety buffers, 5-level ADL queue indicators, and settled funding yield.'
    },
    'desk-oms': {
        path: 'Observation Desk / Positions & Trades / Trade Blotter & Dust',
        title: 'Execution Blotter & Residual Dust Sweeper',
        desc: 'Audit dual-leg fills and automatic single-leg unwinds, export CSV blotters, and sweep fractional coin dust back into USDT.'
    },
    'desk-waterfall': {
        path: 'Observation Desk / Analytics & Safety / PnL Breakdown',
        title: 'PnL Waterfall Attribution & Alpha Decay',
        desc: 'Decompose gross spread, funding yield, and Maker rebates against Taker fees & slippage, plus 50ms/150ms spread survival benchmarks.'
    },
    'desk-shields': {
        path: 'Observation Desk / Analytics & Safety / Safety Shields & Alerts',
        title: 'Black-Swan Defense Shields & Alert Center',
        desc: '24/7 active guards against suspended-wallet fake-spread traps, stablecoin depegs, and single-venue outages, plus risk rejection logs.'
    },
    'desk-fleet': {
        path: 'Observation Desk / Analytics & Safety / Execution Worker Fleet',
        title: 'v3.0 Distributed Execution Worker Fleet & Fencing Leases',
        desc: 'Read-only Desk-API telemetry of registered arb-worker nodes across regions, venue RTT probes, split-brain fencing epochs, sliced risk quotas, and failover audit events.'
    },
    'desk-cluster': {
        path: 'Observation Desk / Analytics & Safety / Intra-Node Shards & Load',
        title: 'Intra-Node Multi-Core Shards & Concurrency Telemetry',
        desc: 'Monitor per-worker decoupled runtime planes, O(1) inverted symbol index pruning, latest-tick conflation backpressure, strategy sandboxes, and async WAL pipelines.'
    },
};

const I18N = {
    zh: {
        dg_overview: '总览与机会',
        d_overview: '实时收益总览',
        d_opps: '实时套利机会',
        dg_market: '行情与连接',
        d_market: '实时盘口与费率',
        d_ws: '行情连接与流量',
        dg_trade: '持仓与成交',
        d_deriv: '期现对冲持仓',
        d_oms: '成交记录与碎币',
        dg_analytics: '收益与安全',
        d_waterfall: '收益构成分析',
        d_shields: '安全保护与告警',
        d_fleet: '执行节点集群拓扑',
        d_cluster: '单节点分片与并发'
    },
    en: {
        dg_overview: 'Overview & Signals',
        d_overview: 'PnL Overview',
        d_opps: 'Live Opportunities',
        dg_market: 'Market & Feeds',
        d_market: 'Orderbooks & Funding',
        d_ws: 'WS Connections',
        dg_trade: 'Positions & Trades',
        d_deriv: 'Hedged Positions',
        d_oms: 'Trade Blotter & Dust',
        dg_analytics: 'Analytics & Safety',
        d_waterfall: 'PnL Breakdown',
        d_shields: 'Safety Shields & Alerts',
        d_fleet: 'Worker Fleet Topology',
        d_cluster: 'Intra-Node Shards'
    }
};

const DEPTH_LABELS = {
    bbo: '一档极速 (BBO)',
    l2_top5: '5档深度 (标准)',
    l2_top20: '20档深度 (防滑点)',
    l2_incremental50: '50档全深度'
};

const DEPTH_LABELS_EN = {
    bbo: 'BBO (Top-of-Book)',
    l2_top5: 'L2 Top-5 (Standard)',
    l2_top20: 'L2 Top-20 (Anti-Slip)',
    l2_incremental50: 'L2 50-Lvl Full Book'
};

function depthLabel(k) {
    return (isEn() ? DEPTH_LABELS_EN : DEPTH_LABELS)[k] || k;
}

const STAGE_LABELS = {
    backtest: '仅回测',
    shadow_paper: '模拟试跑 (不真下单)',
    canary_live: '小额验证 ($250上限)',
    production_live: '正式全额运行'
};

const STAGE_LABELS_EN = {
    backtest: 'Backtest Only',
    shadow_paper: 'Shadow Paper (No Live Orders)',
    canary_live: 'Canary Live ($250 Cap)',
    production_live: 'Production Live'
};

function stageLabel(k) {
    return (isEn() ? STAGE_LABELS_EN : STAGE_LABELS)[k] || k;
}

const ARCH_LABELS = {
    spatial_taker_taker: '跨所现货双边吃单套利',
    spatial_maker_taker: '跨所一挂一吃返佣套利',
    derivatives_funding_lifecycle: '期现对冲吃资金费率',
    auto_graph_triangular: '单交易所三角循环套利',
    vip_volume_rebalance_assist: 'VIP 刷量与零费率搬仓',
    dislocation_wick_sniper: '主从盘插针脱钩狙击套利'
};

const ARCH_LABELS_EN = {
    spatial_taker_taker: 'Cross-CEX Spot Taker-Taker',
    spatial_maker_taker: 'Cross-CEX Maker-Taker Rebate',
    derivatives_funding_lifecycle: 'Delta-Neutral Funding Carry',
    auto_graph_triangular: 'Single-Venue Triangular Cycle',
    vip_volume_rebalance_assist: 'Zero-Fee Rebalance & VIP Assist',
    dislocation_wick_sniper: 'Anchor-Target Dislocation & Wick Sniper'
};

function archLabel(k) {
    return (isEn() ? ARCH_LABELS_EN : ARCH_LABELS)[k] || k;
}

const STRATEGY_GUIDES = {
    spatial_taker_taker: {
        title: '跨所现货搬砖（两边同时一买一卖）',
        oneLiner: '同一个币，哪家交易所便宜就在哪家买，同一秒在贵的那家卖掉，赚中间的差价。',
        example: `比如现在 <strong>ETH</strong> 在币安卖 <strong>3400 刀</strong>，在欧易能卖到 <strong>3408 刀</strong>，两边差了 8 刀。<br/>
如果你从币安买了再提币去欧易卖，路上等好几分钟，差价早没了。所以正确做法是<strong>提前在币安放好 U，在欧易放好 1 个 ETH</strong>：<br/>
• <strong>第 1 步（同一秒）</strong>：币安花 3400 U <strong>买进 1 个 ETH</strong>；<br/>
• <strong>第 2 步（同一秒）</strong>：欧易<strong>卖出 1 个 ETH</strong> 拿到 3408 U。<br/>
<strong>最终结果：</strong>你手里的 ETH 总数还是 1 个没少（只是从欧易挪到了币安），扣掉两边大约 5 刀手续费，你的 U <strong>当场白多了 3 刀</strong>！`,
        prepAndParams: `<strong>1. 开跑前要放什么钱？</strong><br/>
两边交易所<strong>都要放一半 U、一半币</strong>（比如各放 2000 U + 0.5 个 ETH）。只放 U 没币是卖不出去的！<br/>
<span class="muted">（怕手里拿的币跌价？去左边菜单【现货底仓保值对冲】开个等量 1 倍空单锁住，币价怎么跌都不亏本金。）</span><br/><br/>
<strong>2. 参数怎么填？</strong><br/>
• <strong>最低净利要求</strong>：填 <strong>4 ~ 6</strong> 就行（系统已经自动把手续费扣掉了，这里填 5 的意思就是每 1000 刀扣完手续费至少净赚 0.5 刀才动手）；<br/>
• <strong>行情深度</strong>：BTC、ETH 这种大币选<strong>一档</strong>或 <strong>5 档</strong>；挂单少的小币选 <strong>20 档</strong>防止买贵。`,
        pitfalls: `• <strong>一边买成了、另一边没卖掉怎么办？</strong><br/>
偶尔另一边被人抢先买走了，系统会在几毫秒内自动把刚买进来的币原价卖掉（最多亏几美分手续费），绝不会让你单边套住。<br/><br/>
• <strong>一边的币卖光了怎么办？</strong><br/>
跑久了可能欧易的币卖完了、全变成币安的币了。你可以等反向差价出来让它自己搬回去，或者去【跨所资金与划转】挑条便宜的链提过去。<br/><br/>
• <strong>差价大得离谱敢做吗？</strong><br/>
有时候某家交易所暂停充提，价格会差出好几个点（假差价）。系统发现差价太大或充提暂停会自动不买，防你买进提不出来。`
    },
    spatial_maker_taker: {
        title: '跨所挂单搬砖（先挂单省手续费，成交再去另一家补货）',
        oneLiner: '不急着两边直接硬买，先在一家挂个单等着别人来买（省一半手续费），一旦成交立刻去另一家补回来。',
        example: `上面第 1 种策略虽然快，但两边都是直接吃现成的单子，<strong>要交两份最贵的手续费</strong>，平时常见的小差价根本不够交手续费。<br/>
这个策略换了个聪明打法：<br/>
• 比如现在币安 SOL 卖 <strong>100 刀</strong>，你就在 Bybit <strong>挂一个 100.12 刀的卖单</strong>等着（挂单手续费极低，有的平台甚至倒贴你返佣）；<br/>
• 只要有人把你 Bybit 100.12 刀的单子买走了，系统<strong>立马去币安花 100 刀买回来补上</strong>。<br/>
<strong>最终结果：</strong>省掉了一半手续费，别人做不了的小差价你全能做，一天能成交的次数比第 1 种多好几倍！`,
        prepAndParams: `<strong>1. 开跑前要放什么钱？</strong><br/>
和第 1 种一样，两边交易所都要放好 <strong>U 和对应的币</strong>。最好把挂单放在你手续费最便宜的那个交易所账号上。<br/><br/>
<strong>2. 参数怎么填？</strong><br/>
• <strong>最低净利要求</strong>：填 <strong>4 ~ 8</strong>（留一点余量，防止去另一家补货时价格跳了一丁点）；<br/>
• <strong>单笔下单金额</strong>：别设太大，<strong>300 ~ 1500 刀</strong>最好，单子小去另一家补货一秒就能补完；<br/>
• <strong>行情深度</strong>：建议选 <strong>20 档深度</strong>，看得更准。`,
        pitfalls: `• <strong>挂在那里的单子一直没成交要紧吗？</strong><br/>
不要紧，没成交一分钱手续费都不收；一旦另一家参考价格变了，系统会自动帮你撤单重新挂。<br/><br/>
• <strong>什么时候容易吃亏？</strong><br/>
如果刚好遇到大盘突然一根大针暴跌，别人把你的买单砸成交了，你去另一家卖的时候价格可能也掉了一点。所以单笔金额别填太大，震荡行情开它最舒服。`
    },
    derivatives_funding_lifecycle: {
        title: '期现套利吃利息（买现货 + 开等量空单，不赌涨跌白拿利息）',
        oneLiner: '买多少现货，就同时开多少 1 倍合约空单，把币价涨跌完全抵消掉，专门赚每 8 小时发一次的合约利息。',
        example: `行情好的时候大家都爱开合约做多，交易所规定<strong>每 8 小时（一天 3 次）让做多的人给做空的人发一笔“资金费利息”</strong>，很多时候年化能有 <strong>20% ~ 60% 以上</strong>。<br/>
假设你拿 <strong>10000 刀</strong> 出来做 ETH：<br/>
• 拿 <strong>5000 刀买进 ETH 现货</strong>，同时拿剩下 <strong>5000 刀开等量的 1 倍 ETH 空单</strong>；<br/>
• 如果 ETH <strong>涨了 500 刀</strong>：现货赚 500，空单亏 500 —— <strong>抵消完本金还是 10000 刀</strong>；<br/>
• 如果 ETH <strong>跌了 500 刀</strong>：现货亏 500，空单赚 500 —— <strong>抵消完本金依然是 10000 刀</strong>！<br/>
<strong>最终结果：</strong>币价怎么涨跌都伤不到你本金，但<strong>每过 8 小时你就白领一笔利息</strong>！一般拿 1~2 天就把手续费赚回来了，后面拿多久就纯赚多久。等哪天变成空头要倒贴钱了，系统自动帮你把现货和空单一起平掉。`,
        prepAndParams: `<strong>1. 开跑前要放什么钱？（最省心的一种！）</strong><br/>
<strong>只需要在一家交易所里放纯 USDT 就行！</strong>不用提前买币，也不用跨交易所转钱。<br/>
强烈建议用欧易或 Bybit 的<strong>「统一账户 (UTA)」</strong>，买进来的现货也能算保证金，抗暴涨能力强一倍。<br/><br/>
<strong>2. 参数怎么填？</strong><br/>
• <strong>单笔下单金额</strong>：适合大资金稳稳收息，填 <strong>1000 ~ 10000 刀</strong>都可以；<br/>
• <strong>行情深度</strong>：这个不拼毫秒手速，选默认的 <strong>5 档深度</strong>就够了。`,
        pitfalls: `• <strong>唯一的坑：币价猛涨把空单爆仓了怎么办？</strong><br/>
如果你杠杆开太高，遇到币价一天翻倍，现货虽然大赚，但合约空单可能保证金不够被强平。所以系统默认只开 1~3 倍低杠杆，而且只要离强平线不到 <strong>15%</strong>，系统会自动帮你减仓保命，绝不让它单边爆仓。<br/><br/>
• <strong>什么时候适合开？</strong><br/>
看观测端【实时盘口与费率】页面，哪个币标了绿色「高息推荐」（年化 > 25%）开哪个最划算。`
    },
    auto_graph_triangular: {
        title: '单所三角套利（一家交易所内 U → 币A → 币B → 换回 U）',
        oneLiner: '只用一家交易所里的纯 USDT，趁三个币之间的兑换汇率瞬间没对齐，1 秒内倒腾三手换一圈，手里的 U 就变多了。',
        example: `平时大家都在买 <code>BTC/USDT</code> 和 <code>ETH/USDT</code>，其实交易所里还有个直接拿比特币换以太坊的盘子叫 <strong><code>ETH/BTC</code></strong>。<br/>
当比特币突然猛拉的一瞬间，<code>BTC/USDT</code> 已经涨上去了，但 <code>ETH/BTC</code> 还没反应过来，这时候拿 BTC 换 ETH 就等于打折买！系统 1 秒内连走三步：<br/>
• <strong>第 1 步</strong>：拿 <strong>1000 USDT</strong> 买成 BTC；<br/>
• <strong>第 2 步</strong>：立刻拿这些 BTC 换成便宜的 ETH；<br/>
• <strong>第 3 步</strong>：立刻把 ETH 卖回成 USDT —— 到手变成 <strong>1001.5 USDT</strong>！<br/>
<strong>最终结果：</strong>一圈转完不到 1 秒，<strong>手里拿的还是纯 USDT，没留任何币，白赚 1.5 刀</strong>。`,
        prepAndParams: `<strong>1. 开跑前要放什么钱？</strong><br/>
<strong>只在一家交易所（最推荐币安，币对最全）放纯 USDT 就行</strong>，不用去别的交易所开户，也不用提前囤币。<br/>
<strong>重点：一定要开 BNB 抵扣手续费！</strong>因为转一圈要交 3 次手续费，手续费省一点，能做的机会就多一倍。<br/><br/>
<strong>2. 参数怎么填？</strong><br/>
• <strong>最低净利要求</strong>：填 <strong>5 ~ 8</strong>（系统已经扣完 3 次手续费了，这里填的是转完一圈还得净剩多少）；<br/>
• <strong>单笔下单金额</strong>：币换币的盘子没那么厚，填 <strong>500 ~ 2000 刀</strong>最稳，太大了容易买贵。`,
        pitfalls: `• <strong>换了前两步，第三步价格突然变了怎么办？</strong><br/>
系统发现第三步不划算时，会直接把中间拿到的币卖回成 USDT 退出，不把币留在手里过夜。<br/><br/>
• <strong>账户里多出几毛钱卖不掉的零头碎币？</strong><br/>
连换三次经常会剩一点点尾数，去观测端【成交记录与碎币】点一下「一键把碎币换成 USDT」就清干净了。`
    },
    vip_volume_rebalance_assist: {
        title: '自动平衡仓位 & 刷 VIP 交易量（省提币费的辅助工具）',
        oneLiner: '注意：这个不是用来赚差价的！是趁两边价格持平不亏钱时，免费帮你把两边的币和 U 重新平分好，顺便刷交易量升 VIP 的工具。',
        example: `<strong>什么时候最需要开它？</strong><br/>
• <strong>场景 1（不花提币费把仓位搬平）</strong>：比如你跑了一上午跨所搬砖，结果币安的 ETH 全卖光只剩 U 了，欧易的 U 全买成 ETH 了，两边卡住没法继续跑了。如果去链上提币，又要交提币费又要干等十几分钟。开了它之后，只要两边价格刚好差不多（<strong>算上手续费不亏钱</strong>），它就自动在币安买回 ETH、欧易卖掉 ETH —— <strong>一分钱不亏就把两边仓位重新平分好了</strong>！<br/><br/>
• <strong>场景 2（刷交易量升交易所 VIP）</strong>：交易所 VIP 越高手续费越便宜。它专门挑“不亏钱打平”的机会帮你凑够 30 天交易量，等你升了 VIP，前面几个主力策略每天能省下一大笔手续费。`,
        prepAndParams: `<strong>参数怎么填？</strong><br/>
• <strong>最低净利要求</strong>：填 <strong>0.1 ~ 1</strong> 就行（意思是不亏钱、保本或者微赚几美分就可以动手搬仓）；<br/>
• <strong>单笔下单金额</strong>：填 <strong>500 ~ 2000 刀</strong>分批慢慢搬；<br/>
• 平时仓位挺平衡、也不急着刷 VIP 的时候，把它设成<strong>「已暂停」</strong>关掉就行。`,
        pitfalls: `• <strong>会不会为了刷量一直亏手续费？</strong><br/>
不会，系统算死了一定要覆盖掉两边手续费（不亏钱）才会动手，而且同样受全局每日最大亏损停机线保护，放心用。`
    },
    dislocation_wick_sniper: {
        title: '主从盘插针脱钩狙击（抓小所流动性真空大针，大所同步锁仓吃大肉）',
        oneLiner: '拿币安和欧易两家大所当真实价格标尺，趁某个薄盘交易所被砸出大针或做市商撤单脱钩时瞬间抄底，同一秒在币安开空单把风险锁死，等价格恢复平仓吃大肉。',
        example: `平时第 1 种跨所搬砖策略看到差价超过 <strong>1.5%</strong> 会自动拒单（怕是黑客盗币或暂停充提的假差价）。但币圈经常有<strong>真送钱的插针</strong>：某个二线所挂单薄，大户一脚市价单把 <strong>SOL 从 100 刀砸到 96.8 刀（跌了 3.2%）</strong>，而同一秒<strong>币安和欧易都稳稳停在 100 刀</strong>！<br/>
系统靠<strong>「双大所比对」</strong>一眼认出这是单所插针，1 秒内干两件事：<br/>
• <strong>第 1 步（抄底针尖）</strong>：立马在插针的那家交易所花 <strong>968 U 抄底买进 10 个 SOL 现货</strong>；<br/>
• <strong>第 2 步（大所锁死风险）</strong>：<strong>同一毫秒在币安开出 10 个 SOL 的 1 倍永续空单（开在 100 刀）</strong>！<br/>
<strong>最终结果：</strong>哪怕下一秒大盘真崩到 80 刀，你币安空单赚的钱也完全兜底！而几秒钟后小所价格弹回 100 刀，两边一平仓，<strong>单笔直接净赚 30 多刀（3%+ 暴利）</strong>！`,
        prepAndParams: `<strong>1. 开跑前要放什么钱？</strong><br/>
• 在容易出插针的目标交易所放好 <strong>USDT</strong>（专门用来接下插针抄底；如果手头也有现货，遇到向上暴拉插针也能高价卖掉并在大所买回）；<br/>
• 在<strong>币安主账户</strong>放好 <strong>USDT 合约保证金</strong>，用来在抄底的同一毫秒开 1 倍对冲空单锁住利润。<br/><br/>
<strong>2. 参数怎么填？</strong><br/>
• <strong>脱钩触发区间</strong>：默认 <strong>1.6% ~ 12%（160 ~ 1200 bps）</strong>才出手，既避开普通小差价，又防住暴雷归零币；<br/>
• <strong>单笔下单金额</strong>：薄盘交易所针尖挂单有限，填 <strong>600 ~ 2500 刀</strong>最容易一口气吃满针尖；<br/>
• <strong>行情深度</strong>：必须选 <strong>20 档深度 (L2Top20)</strong>，系统算完针尖真实可成交均价依然暴赚才会扣扳机。`,
        pitfalls: `• <strong>怎么防止买到交易所暴雷、黑客增发或关门停提的“死币”？（四道保命铁律）</strong><br/>
1. <strong>双大所铁锚校验</strong>：必须<strong>币安 + 欧易</strong>两家大所价格完全一致（差距 &lt; 0.25%），证明全网基本面没崩，纯粹是那一家小所流动性断档；<br/>
2. <strong>充提开放硬校验</strong>：一旦目标交易所暂停了该币种的充币或提币，风控当场一票否决绝不抄底；<br/>
3. <strong>12% 暴雷熔断顶</strong>：如果偏离超过 12%（比如跌了 40%），极可能是合约漏洞增发或交易所跑路，系统自动放弃不接飞刀；<br/>
4. <strong>币安 1 倍空单秒锁</strong>：绝不裸拿现货赌反弹，抄底同时币安空单已经锁死利润！`
    }
};

const STRATEGY_GUIDES_EN = {
    spatial_taker_taker: {
        title: 'Cross-Exchange Spot Spatial Arbitrage (Simultaneous Buy & Sell)',
        oneLiner: 'Buy a coin on whichever exchange is cheaper and sell the exact same amount in the same millisecond on the pricier exchange to pocket the spread.',
        example: `Suppose <strong>ETH</strong> is trading at <strong>$3,400</strong> on Binance while selling at <strong>$3,408</strong> on OKX — an $8 spread.<br/>
If you bought on Binance and withdrew on-chain to OKX, the spread would vanish long before confirmation. Instead, you <strong>pre-position USDT on Binance and 1 ETH on OKX</strong>:<br/>
• <strong>Leg 1 (Same millisecond)</strong>: Spend 3,400 USDT on Binance to <strong>buy 1 ETH</strong>;<br/>
• <strong>Leg 2 (Same millisecond)</strong>: <strong>Sell 1 ETH</strong> on OKX for 3,408 USDT.<br/>
<strong>Net Result:</strong> Your total ETH holding is still 1 ETH (shifted from OKX to Binance), and after ~$5 in dual-leg fees your USDT balance is <strong>instantly +$3 richer</strong> with zero directional exposure.`,
        prepAndParams: `<strong>1. Capital Preparation</strong><br/>
Hold <strong>50% USDT and 50% Coin on both exchanges</strong> (e.g., $2,000 USDT + 0.5 ETH each). You cannot sell on the expensive venue without inventory!<br/>
<span class="muted">(Worried about coin price drops? Open a 1x short hedge in [Spot Inventory Hedge] to lock 100% of your USD principal.)</span><br/><br/>
<strong>2. Recommended Parameters</strong><br/>
• <strong>Min Net Edge</strong>: Set <strong>4 ~ 6 bps</strong> (fees are already deducted automatically; 5 bps = at least $0.50 net profit per $1,000 traded);<br/>
• <strong>Market Depth</strong>: Use <strong>BBO</strong> or <strong>L2 Top-5</strong> for BTC/ETH; use <strong>L2 Top-20</strong> for thinner altcoins to avoid slippage.`,
        pitfalls: `• <strong>What if one leg fills and the other misses?</strong><br/>
If liquidity disappears on the second leg, the engine automatically flattens the filled leg within milliseconds (costing only a few cents in fees) so you never hold naked directional risk.<br/><br/>
• <strong>What if one side runs out of coin inventory?</strong><br/>
Wait for reverse spreads to naturally move inventory back, or use [Cross-Exchange Transfers] to rebalance via low-fee chains like Arbitrum.<br/><br/>
• <strong>Are huge 3%+ spreads safe?</strong><br/>
Abnormally wide spreads usually mean deposits/withdrawals are suspended. Our Fake-Spread Trap Shield automatically blocks entry above 150 bps or on frozen wallets.`
    },
    spatial_maker_taker: {
        title: 'Cross-Exchange Maker-Taker Arbitrage (Rest Limit Order First to Cut Fees in Half)',
        oneLiner: 'Instead of paying two expensive Taker fees, rest a limit order on one exchange first (near-zero fee or Maker rebate) and immediately hedge on the second exchange once filled.',
        example: `Strategy #1 is fast, but crossing the spread on both sides pays <strong>two Taker fees</strong>, making small everyday spreads unprofitable.<br/>
Maker-Taker flips the fee math in your favor:<br/>
• Suppose SOL is <strong>$100.00</strong> on Binance. You rest a passive <strong>Limit Sell at $100.12</strong> on Bybit (paying ~0 Maker fee or earning a negative Maker rebate);<br/>
• The instant someone buys your $100.12 order on Bybit, the engine <strong>immediately buys SOL at $100.00 on Binance</strong> to replenish inventory.<br/>
<strong>Net Result:</strong> Cutting fees in half unlocks tight spreads other bots ignore, multiplying daily trade frequency several times over!`,
        prepAndParams: `<strong>1. Capital Preparation</strong><br/>
Just like Strategy #1, hold both <strong>USDT and Base Coin</strong> across your paired exchanges. Place the passive Maker leg on the account with your best Maker fee / VIP rebate.<br/><br/>
<strong>2. Recommended Parameters</strong><br/>
• <strong>Min Net Edge</strong>: Set <strong>4 ~ 8 bps</strong> (leaves a small cushion in case the hedge venue ticks by 1-2 bps);<br/>
• <strong>Order Notional</strong>: Keep moderate at <strong>$300 ~ $1,500</strong> so the Taker hedge leg fills 100% on top-of-book depth;<br/>
• <strong>Market Depth</strong>: <strong>L2 Top-20</strong> is recommended for accurate depth VWAP tracking.`,
        pitfalls: `• <strong>Does an unfilled resting limit order cost anything?</strong><br/>
Zero! Unfilled Maker orders pay $0 in fees, and whenever the reference venue moves, the engine cancels and re-quotes automatically.<br/><br/>
• <strong>When should I be careful?</strong><br/>
During sudden flash crashes, an aggressive sweep can fill your Maker bid right as the hedge venue ticks lower. Keep single-order size modest — range-bound markets are its sweet spot.`
    },
    derivatives_funding_lifecycle: {
        title: 'Delta-Neutral Cash & Carry (Buy Spot + Short 1x Perp to Collect Funding Yield)',
        oneLiner: 'Buy Spot and short the exact same quantity on 1x Perpetual futures so price swings cancel out to zero while collecting 8-hour funding payments.',
        example: `In bullish markets, Perpetual traders pay shorts a <strong>Funding Fee every 8 hours (3x/day)</strong> — often yielding <strong>20% ~ 60%+ APR</strong>.<br/>
Suppose you allocate <strong>$10,000</strong> to ETH Cash & Carry:<br/>
• Buy <strong>$5,000 of ETH Spot</strong> and open a matching <strong>$5,000 1x ETH Perp Short</strong>;<br/>
• If ETH <strong>rises +$500</strong>: Spot gains +$500, Perp short loses -$500 — <strong>principal stays $10,000</strong>;<br/>
• If ETH <strong>drops -$500</strong>: Spot loses -$500, Perp short gains +$500 — <strong>principal still stays $10,000</strong>!<br/>
<strong>Net Result:</strong> Zero price-direction risk while collecting funding payouts every 8 hours. Entry fees typically break even in 1-2 days, and the system unwinds both legs automatically if funding turns negative.`,
        prepAndParams: `<strong>1. Capital Preparation (Simplest Setup!)</strong><br/>
<strong>You only need pure USDT on a single exchange!</strong> No pre-bought coins and no cross-exchange transfers needed.<br/>
Using an OKX or Bybit <strong>Unified Trading Account (UTA)</strong> is highly recommended so your Spot leg counts as shared margin collateral.<br/><br/>
<strong>2. Recommended Parameters</strong><br/>
• <strong>Order Notional</strong>: Scales smoothly for larger capital — <strong>$1,000 ~ $10,000</strong> per tranche;<br/>
• <strong>Market Depth</strong>: Not a sub-millisecond race; standard <strong>L2 Top-5</strong> depth is ideal.`,
        pitfalls: `• <strong>What if a violent rally threatens to liquidate the short leg?</strong><br/>
We cap leverage at 1x-3x, and if Liquidation Distance ever drops below <strong>15%</strong>, the engine automatically deleverages both legs synchronously before liquidation can occur.<br/><br/>
• <strong>Which coin should I pick?</strong><br/>
Check [Orderbooks & Funding] on the Observation Desk and target pairs badged green with <strong>High Yield (> 25% APR)</strong>.`
    },
    auto_graph_triangular: {
        title: 'Single-Exchange Triangular Arbitrage (USDT -> Coin A -> Coin B -> USDT)',
        oneLiner: 'Using pure USDT inside one exchange, exploit fleeting cross-rate mispricings across three pairs within <1 second to end up with more USDT.',
        example: `Everyone watches <code>BTC/USDT</code> and <code>ETH/USDT</code>, but exchanges also list the direct cross pair <strong><code>ETH/BTC</code></strong>.<br/>
When BTC spikes abruptly, <code>BTC/USDT</code> jumps first while <code>ETH/BTC</code> lags by a fraction of a second — letting you buy ETH at an implied discount:<br/>
• <strong>Leg 1</strong>: Spend <strong>1,000 USDT</strong> to buy BTC;<br/>
• <strong>Leg 2</strong>: Immediately swap that BTC into discounted ETH via <code>ETH/BTC</code>;<br/>
• <strong>Leg 3</strong>: Immediately sell ETH back into USDT — receiving <strong>1,001.50 USDT</strong>!<br/>
<strong>Net Result:</strong> All 3 legs finish in under 1 second, leaving you in <strong>100% pure USDT with +$1.50 net profit</strong> and zero overnight coin inventory.`,
        prepAndParams: `<strong>1. Capital Preparation</strong><br/>
<strong>Deposit pure USDT on a single exchange (Binance recommended for deepest cross-pair liquidity)</strong>.<br/>
<strong>Tip: Enable BNB fee discount!</strong> Because a cycle pays 3 legs of fees, a 25% BNB fee discount doubles the number of profitable cycles.<br/><br/>
<strong>2. Recommended Parameters</strong><br/>
• <strong>Min Net Edge</strong>: Set <strong>5 ~ 8 bps</strong> (all 3 leg fees are already deducted by the engine);<br/>
• <strong>Order Notional</strong>: Cross pairs (<code>ETH/BTC</code>, <code>SOL/BTC</code>) have thinner books — <strong>$500 ~ $2,000</strong> avoids slippage.`,
        pitfalls: `• <strong>What if Leg 3 moves after Leg 1 & 2 fill?</strong><br/>
The coordinator immediately exits the intermediate coin back to USDT at market so you never hold unhedged altcoins overnight.<br/><br/>
• <strong>Tiny leftover coin fractions?</strong><br/>
3-leg fills leave small lot-step dust; click [Sweep Dust to USDT] in [Trade Blotter & Dust] anytime to convert them cleanly.`
    },
    vip_volume_rebalance_assist: {
        title: 'Zero-Fee Inventory Rebalancer & VIP Volume Farming Assistant',
        oneLiner: 'Note: This is an operational utility, not a profit-seeking alpha bot! It rebalances split coin/USDT inventory at break-even (saving withdrawal fees) while building 30-day VIP volume.',
        example: `<strong>When is this tool most useful?</strong><br/>
• <strong>Use Case 1 (Zero-Withdrawal-Fee Inventory Rebalance)</strong>: After a busy morning of spatial arbitrage, Binance might hold only USDT while OKX holds all your ETH. Instead of paying on-chain gas fees and waiting 15 minutes, this bot waits for moments when prices align at <strong>zero net loss after fees</strong>, buying ETH back on Binance and selling on OKX for free!<br/><br/>
• <strong>Use Case 2 (Climbing Exchange VIP Fee Tiers)</strong>: Higher 30-day volume unlocks lower Taker/Maker fees across all your primary alpha strategies.`,
        prepAndParams: `<strong>Recommended Parameters</strong><br/>
• <strong>Min Net Edge</strong>: Set <strong>0.1 ~ 1.0 bps</strong> (executes at break-even or +a few cents after covering dual-leg fees);<br/>
• <strong>Order Notional</strong>: <strong>$500 ~ $2,000</strong> in gradual tranches;<br/>
• Keep it <strong>Paused</strong> whenever your inventory is already balanced and you aren't farming a VIP tier.`,
        pitfalls: `• <strong>Could it bleed fees trying to farm volume?</strong><br/>
No — the engine strictly requires gross spread to cover 100% of dual-leg fees (net >= +0.1 bps) and remains bound by the global Daily Drawdown Kill-Switch.`
    },
    dislocation_wick_sniper: {
        title: 'Anchor-Target Dislocation & Flash-Wick Sniper (Dual-Anchor Consensus + 1x Perp Lock)',
        oneLiner: 'Use Binance + OKX dual-anchor consensus as your true fair-price ruler: when a thin/lagging exchange suffers a 1.6%~12% flash wick, snipe the discounted Spot and simultaneously lock 100% directional risk with a 1x Perp short on Binance.',
        example: `Standard spatial arbitrage blocks spreads above <strong>1.5% (150 bps)</strong> to avoid frozen-wallet traps. Yet crypto venues frequently suffer genuine <strong>single-venue liquidity vacuums</strong>: suppose a whale market-sells on a thinner exchange, wicking <strong>SOL from $100.00 down to $96.80 (-3.2%)</strong> while <strong>both Binance and OKX stand rock-solid at $100.00</strong>!<br/>
Using <strong>Dual-Anchor Consensus</strong>, the sniper verifies global fair value hasn't broken and fires two legs in the same millisecond:<br/>
• <strong>Leg 1 (Snipe the Wick)</strong>: Spend <strong>968 USDT</strong> on the dislocated exchange to <strong>buy 10 SOL Spot</strong> at the wick tip;<br/>
• <strong>Leg 2 (Lock Delta on Primary Anchor)</strong>: Simultaneously open a <strong>10 SOL 1x Perp Short at $100.00 on Binance</strong>!<br/>
<strong>Net Result:</strong> Even if the entire market crashes to $80 a second later, your Binance Perp short protects 100% of principal! Once the thin book mean-reverts back to $100, unwinding both legs pockets <strong>+$30+ net profit (>3% capture in one shot)</strong>!`,
        prepAndParams: `<strong>1. Capital Preparation</strong><br/>
• Hold <strong>USDT</strong> on thinner/secondary exchanges to snipe downward flash wicks (and optional working Spot inventory to sell upward short-squeeze spikes);<br/>
• Hold <strong>USDT Perp margin on your Primary Anchor (Binance)</strong> so the instant 1x short hedge executes without margin rejection.<br/><br/>
<strong>2. Recommended Parameters</strong><br/>
• <strong>Dislocation Band</strong>: Default <strong>160 ~ 1,200 bps (1.6% ~ 12.0%)</strong> — above normal spatial spreads, capped below catastrophic exploit drops;<br/>
• <strong>Order Notional</strong>: Thin-book wicks have limited tip liquidity — <strong>$600 ~ $2,500</strong> fills cleanly without self-slippage;<br/>
• <strong>Market Depth</strong>: Always use <strong>L2 Top-20</strong> so L2 VWAP confirms real fillable depth at the wick price.`,
        pitfalls: `• <strong>How do we avoid catching a "falling knife" from an exchange hack, token exploit, or frozen wallet? (4 Iron Safeguards)</strong><br/>
1. <strong>Dual-Anchor Consensus (&le; 25 bps)</strong>: Both <strong>Binance AND OKX</strong> must agree tightly on fair value, proving the move is an isolated single-venue liquidity vacuum rather than a fundamental crash;<br/>
2. <strong>Mandatory Open-Wallet Gate</strong>: If deposits or withdrawals on the target exchange are suspended in [Coin Precision & Wallets], RiskEngine vetoes the snipe immediately;<br/>
3. <strong>1,200 bps (12%) Exploit Ceiling</strong>: Deviations >12% (e.g., -40% infinite-mint exploit or insolvency) are automatically blocked;<br/>
4. <strong>Instant 1x Perp Delta Lock</strong>: Never holds naked Spot hoping for a bounce — directional Beta is neutralized on millisecond zero!`
    }
};

function buildStrategyGuideHtml(archKey) {
    const dict = isEn() ? STRATEGY_GUIDES_EN : STRATEGY_GUIDES;
    const g = dict[archKey] || dict.spatial_taker_taker;
    return `
        <div class="guide-hero">
            <div class="guide-hero-title">${g.title}</div>
            <div class="guide-hero-summary"><strong>${t('说明：', 'Summary: ')}</strong>${g.oneLiner}</div>
        </div>
        <div class="guide-card">
            <div class="guide-card-title">${t('💡 举个真实例子：钱到底是怎么赚到手的？', '💡 Real-World Example: How Does It Make Money?')}</div>
            <div class="guide-card-body">${g.example}</div>
        </div>
        <div class="guide-grid">
            <div class="guide-card">
                <div class="guide-card-title">${t('💰 开跑前准备 & 参数怎么填？', '💰 Capital Prep & Recommended Parameters')}</div>
                <div class="guide-card-body">${g.prepAndParams}</div>
            </div>
            <div class="guide-card">
                <div class="guide-card-title">${t('⚠️ 会亏钱吗？有啥要注意的坑？', '⚠️ Key Risks & Built-in Safeguards')}</div>
                <div class="guide-card-body">${g.pitfalls}</div>
            </div>
        </div>
    `;
}

function renderModalStrategyGuide(archKey) {
    activeGuideArch = archKey;
    document.querySelectorAll('#modal-seg-strategy-guide .inline-seg-btn').forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-arch') === archKey);
    });
    const el = document.getElementById('modal-strategy-guide-content');
    if (el) el.innerHTML = buildStrategyGuideHtml(archKey);
}

function updateGuideModalHeaderTitle() {
    const titleEl = document.getElementById('modal-guide-title');
    if (!titleEl) return;
    if (activeGuideCustomTitle) {
        titleEl.textContent = t(`策略详解：${activeGuideCustomTitle}`, `Strategy Guide: ${activeGuideCustomTitle}`);
    } else {
        titleEl.textContent = t('策略详解：这 6 种策略到底是怎么赚钱的？', 'Strategy Guide: How Each of the 6 Arbitrage Strategies Works');
    }
}

function openStrategyGuideModal(archKey, customTitle) {
    const key = STRATEGY_GUIDES[archKey] ? archKey : 'spatial_taker_taker';
    activeGuideArch = key;
    activeGuideCustomTitle = customTitle || null;
    updateGuideModalHeaderTitle();
    renderModalStrategyGuide(key);
    openModal('modal-strategy-guide');
}

function showToast(msg, isError = false) {
    const el = document.getElementById('toast');
    if (!el) return;
    el.textContent = msg;
    el.className = isError ? 'toast show error' : 'toast show';
    setTimeout(() => { el.className = 'toast'; }, 3500);
}

function roleDisplayLabel(role) {
    const map = isEn() ? {
        viewer: 'Read-Only Observer',
        quant_operator: 'QuantOperator (Read-Only View)',
        risk_officer: 'RiskOfficer (Read-Only View)',
        super_admin: 'SuperAdmin (Read-Only View)'
    } : {
        viewer: '只读观察员',
        quant_operator: '交易操作员 (只读视图)',
        risk_officer: '风控总监 (只读视图)',
        super_admin: '超级管理员 (只读视图)'
    };
    return map[role] || role;
}

function showLoginGate(errorMsg = '') {
    if (wsReconnectTimer) {
        clearTimeout(wsReconnectTimer);
        wsReconnectTimer = null;
    }
    if (activeWs) {
        try { activeWs.onclose = null; activeWs.close(); } catch (_) {}
        activeWs = null;
    }
    document.getElementById('app-shell')?.classList.add('hidden');
    document.getElementById('auth-login-screen')?.classList.remove('hidden');
    const errBox = document.getElementById('login-error');
    if (errBox) {
        if (errorMsg) {
            errBox.textContent = errorMsg;
            errBox.classList.remove('hidden');
        } else {
            errBox.textContent = '';
            errBox.classList.add('hidden');
        }
    }
}

function enterAuthenticatedDesk(userObj) {
    currentUser = userObj;
    document.getElementById('auth-login-screen')?.classList.add('hidden');
    document.getElementById('app-shell')?.classList.remove('hidden');
    updateDeskUserPill();
}

function updateDeskUserPill() {
    if (!currentUser) return;
    const pill = document.getElementById('auth-user-pill');
    if (pill) {
        pill.textContent = `${currentUser.username} · ${roleDisplayLabel(currentUser.role)}`;
    }
}

async function deskFetch(url, options = {}) {
    const headers = Object.assign({
        'Content-Type': 'application/json'
    }, options.headers || {});
    if (sessionToken) {
        headers['Authorization'] = `Bearer ${sessionToken}`;
    }
    const targetUrl = /^https?:\/\//i.test(url) ? url : `${deskApiOrigin}${url}`;
    const res = await fetch(targetUrl, Object.assign({}, options, { headers }));
    const data = await res.json().catch(() => ({}));

    if (res.status === 401 && !url.endsWith('/api/desk/auth/login')) {
        sessionToken = '';
        currentUser = null;
        localStorage.removeItem(DESK_SESSION_STORAGE_KEY);
        showLoginGate(data.error || t('观测会话已过期或账号已被停用，请重新登录', 'Observation session expired or revoked. Please sign in again.'));
        throw new Error(data.error || 'Unauthorized');
    }

    if (!res.ok || data.ok === false) {
        throw new Error(data.error || data.message || `HTTP Error (${res.status})`);
    }
    return data;
}

async function submitDeskLogin(ev) {
    ev.preventDefault();
    const username = (document.getElementById('login-username')?.value || '').trim();
    const password = document.getElementById('login-password')?.value || '';
    const btn = document.getElementById('btn-login-submit');
    const errBox = document.getElementById('login-error');
    if (errBox) errBox.classList.add('hidden');
    if (btn) btn.disabled = true;

    try {
        const res = await fetch(`${deskApiOrigin}/api/desk/auth/login`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ username, password })
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok || !data.ok || !data.session?.token) {
            throw new Error(data.error || `Authentication failed (HTTP ${res.status})`);
        }
        sessionToken = data.session.token;
        localStorage.setItem(DESK_SESSION_STORAGE_KEY, sessionToken);
        document.getElementById('login-password').value = '';
        enterAuthenticatedDesk(data.session);
        await loadInitialDeskState();
        showToast(t(
            `已进入只读实时观测台：${data.session.display_name}`,
            `Signed into Read-Only Observation Desk: ${data.session.display_name}`
        ));
    } catch (err) {
        if (errBox) {
            errBox.textContent = err.message;
            errBox.classList.remove('hidden');
        }
    } finally {
        if (btn) btn.disabled = false;
    }
}

async function logoutDesk() {
    try {
        if (sessionToken) {
            await fetch(`${deskApiOrigin}/api/desk/auth/logout`, {
                method: 'POST',
                headers: { 'Authorization': `Bearer ${sessionToken}` }
            });
        }
    } catch (_) {}
    sessionToken = '';
    currentUser = null;
    latestState = null;
    localStorage.removeItem(DESK_SESSION_STORAGE_KEY);
    showLoginGate();
    showToast(t('已退出实时观测台', 'Signed out of Observation Desk'));
}

async function downloadDeskExecutionsCsv() {
    try {
        const res = await fetch(`${deskApiOrigin}/api/desk/export/executions.csv`, {
            headers: sessionToken ? { 'Authorization': `Bearer ${sessionToken}` } : {}
        });
        if (!res.ok) throw new Error(`CSV export failed (HTTP ${res.status})`);
        const blob = await res.blob();
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = 'arbitrage_executions.csv';
        document.body.appendChild(a);
        a.click();
        a.remove();
        URL.revokeObjectURL(url);
        showToast(t('已导出最新成交对账单 CSV', 'Exported execution blotter CSV'));
    } catch (e) {
        showToast(e.message, true);
    }
}

function toggleMenuGroup(groupId) {
    const el = document.getElementById(groupId);
    if (el) el.classList.toggle('hidden');
}

const BUILTIN_ZH_NAMES = {
    'Majors High-Freq Spatial (IOC)': '主流币跨所极速搬砖策略',
    'Altcoin Lead-Lag Maker-Taker': '山寨币一挂一吃返佣策略',
    'UTA Delta-Neutral Funding Carry (TWAP)': '统一账户期现吃资金费率策略',
    'Binance Auto-Graph Triangular': '币安单所三角循环套利策略',
    'Anchor-Target Wick & Dislocation Sniper': '主从盘插针脱钩回归狙击策略',
    'Anchor-Target Dislocation & Wick Sniper': '主从盘插针脱钩回归狙击策略',
    'Anchor-Target Flash-Wick & Dislocation Sniper': '主从盘极端插针与价格脱钩狙击策略',
    'Conservative UTA Cash & Carry Yield': '稳健期现吃资金费率策略',
    'Majors BBO Ultra-Low-Latency Spatial': '主流币一档极速跨所吃单策略',
    'VIP Volume Farming & Zero-Fee Rebalancer': 'VIP 晋升刷量与零费率搬仓策略',
    'Binance Master (Classic)': '币安主账户 (普通分仓)',
    'OKX Institutional UTA': '欧易统一保证金账户 (UTA)',
    'Bybit Prop Sub-01 (UTA)': 'Bybit 做市子账户 (UTA)'
};

function localizeName(raw) {
    if (currentLang === 'zh' && BUILTIN_ZH_NAMES[raw]) {
        return BUILTIN_ZH_NAMES[raw];
    }
    return raw;
}

function localizeStrategyLabel(raw) {
    if (!raw) return '--';
    const key = String(raw).toLowerCase();
    if (isEn()) {
        if (key.includes('dislocation') || key.includes('wick')) return 'Wick Dislocation';
        if (key.includes('maker')) return 'Maker-Taker Rebate';
        if (key.includes('spatial')) return 'Cross-CEX Spatial';
        if (key.includes('funding')) return 'Funding Carry';
        if (key.includes('triangular')) return 'Triangular Cycle';
        return raw;
    }
    if (key.includes('dislocation') || key.includes('wick')) return '插针脱钩狙击';
    if (key.includes('spatial')) return '跨所现货搬砖';
    if (key.includes('funding')) return '期现吃资金费';
    if (key.includes('triangular')) return '单所三角循环';
    if (key.includes('maker')) return '一挂一吃返佣';
    return localizeName(raw);
}

function strategyTagClass(raw) {
    const key = String(raw || '').toLowerCase();
    if (key.includes('dislocation') || key.includes('wick')) return 'tag-negative';
    if (key.includes('funding')) return 'tag-positive';
    if (key.includes('triangular')) return 'tag-warning';
    return 'tag-cyan';
}

function localizeTradeSummary(raw) {
    if (!raw || isEn()) return raw || '';
    return String(raw)
        .replace(/Dislocation Wick Snipe/gi, '插针脱钩狙击')
        .replace(/Dislocation Spike Sell/gi, '暴拉脱钩高抛')
        .replace(/Cash & Carry/gi, '期现对冲吃息')
        .replace(/Spot Buy/gi, '现货买入')
        .replace(/Perp Short/gi, '永续做空')
        .replace(/\bBuy\b/gi, '买入')
        .replace(/\bSell\b/gi, '卖出')
        .replace(/\bon Binance\b/gi, '于币安')
        .replace(/\bon OKX\b/gi, '于欧易')
        .replace(/\bon Bybit\b/gi, '于Bybit')
        .replace(/\bAPR\b/g, '年化')
        .replace(/\bCycle\b/gi, '三角闭环');
}

function localizeSeverity(sev) {
    const s = String(sev || '').toLowerCase();
    if (isEn()) {
        if (s === 'critical') return 'Critical';
        if (s === 'warning') return 'Warning';
        return 'Info';
    }
    if (s === 'critical') return '严重告警';
    if (s === 'warning') return '风险提醒';
    return '系统通知';
}

// Reversible static DOM translation dictionary for static labels, headers, buttons, options & callouts
const CALLOUT_EN_MAP = [
    ['商业级分布式管控与执行分离架构', '<strong>Commercial Distributed Control-Plane &amp; Autonomous Worker Architecture (v3.0):</strong> Standalone Frontend Web apps (Admin <code>:3000</code> &amp; Desk <code>:3001</code>) connect independently to <strong><code>Admin-API (:8080)</code></strong> and physically read-only <strong><code>Desk-API (:8081)</code></strong>, while pure headless <strong><code>arb-worker</code></strong> execution nodes auto-register heartbeats and measured exchange RTTs across regions. Built with 5 proactive safeguards: <strong>Monotonic Fencing Lease Epochs (Zero Split-Brain) + Exchange RTT Affinity Scheduling + Dynamic Risk Quota Slicing + Graceful Maintenance Drain + Automatic Dead-Node Failover</strong>, while keeping <code>0.1 &micro;s</code> lock-free multi-shard execution inside every worker!'],
    ['期现对冲稳健收息说明', '<strong>Delta-Neutral Cash &amp; Carry Guide:</strong> The engine buys Spot and shorts an equal notional of 1x Perpetual futures so price swings cancel out to zero, capturing 8h/4h funding payouts. If Liquidation Distance drops below <strong>15%</strong>, both legs automatically deleverage to prevent liquidation.'],
    ['欢迎使用套利系统管理后台', '<strong>Welcome to ArbitrageOS Admin Console!</strong> Complete just 3 steps to start automated multi-exchange arbitrage: ① Configure accounts &amp; fees in <strong>[Exchange Accounts]</strong> &rarr; ② Select active pairs, accounts &amp; depth in <strong>[Trading Pairs Rules]</strong> &rarr; ③ Enable or stage strategies in <strong>[Strategy Management]</strong>.'],
    ['银行级加密', '<strong>Security &amp; Gross-Up Note:</strong> You may bind multiple master or sub-accounts per exchange. API secrets are encrypted with <strong>AES-256-GCM</strong> at rest and never returned in plaintext. When BNB/OKB fee discount is unchecked, Spot Buy orders automatically gross up base quantity so net received coins match the short/sell leg.'],
    ['为什么要设置行情深度', '<strong>Why Configure Market Depth?</strong> Exchanges enforce strict WebSocket rate limits and VIP tiers (full L2 books consume high bandwidth, and Bybit caps each SUBSCRIBE frame to 10 topics). Select your default tier below — the governor automatically batches subscriptions, opens new WS shards above capacity, and <strong>unsubscribes idle pairs</strong>.'],
    ['不同交易所对同一个币', '<strong>Precision &amp; Wallet Health Note:</strong> Exchanges define different lot steps and Perp contract multipliers (e.g., 1 OKX BTC Perp contract = 0.01 BTC). Orders are automatically quantized to cross-venue LCM steps. If an exchange suspends deposits/withdrawals, mark it paused on the right to halt spatial arbitrage on that asset.'],
    ['核心配置页', '<strong>Core Routing Matrix:</strong> Govern <strong>which trading pairs are allowed, which exchange accounts trade each pair, and per-symbol market depth overrides</strong>. Use the toggle switch to enable/unsubscribe pairs on the fly, or click <strong>[Edit]</strong> to bind accounts and thresholds.'],
    ['为什么要用系统的跨所划转登记', '<strong>Why Use Protected Cross-Exchange Transfers?</strong> Spatial arbitrage eventually shifts USDT to Venue A and Coins to Venue B. Initiating transfers below: 1) Auto-selects the cheapest open blockchain on both venues (e.g., Arbitrum at $0.10 fee); 2) <strong>In-Flight NAV Protection:</strong> funds confirming on-chain remain counted in Protected Total NAV so withdrawals never false-trigger the Daily Drawdown Kill-Switch.'],
    ['什么是现货底仓保值对冲', '<strong>What Is Macro Spot Working-Inventory Hedging?</strong> Cross-exchange spatial arbitrage requires holding working BTC/ETH/SOL spot inventory ready to sell. Click <strong>[Sync 100% Base-Inventory Hedge]</strong> below to open matching 1x Perp shorts against your aggregate spot holdings — locking in USD principal value even if the crypto market drops 20%.'],
    ['为什么跑 500 个币对', '<strong>How ArbitrageOS Scales to 500+ Pairs &times; 100+ Strategies Inside Each Worker Node:</strong> Every <code>arb-worker</code> runs a decoupled <strong>Multi-Crate Rust Runtime</strong> with <strong>4 Isolated Planes + O(1) FNV-1a Inverted Symbol Index + Consistent-Hash Partitioned Shards + Latest-Tick Conflation Mailboxes + Per-Strategy <code>catch_unwind</code> Fault Sandboxes + Async Write-Behind WAL Batching</strong>.']
];

const STATIC_ATTR_EN = {
    '当前登录角色权限': 'Active RBAC Role',
    '点击配置独立后端 Control-API / Desk-API 地址': 'Click to configure separated Control-API / Desk-API endpoint',
    '按币种搜索 (如 BTC、ETH、SOL)...': 'Filter by pair (e.g. BTC, ETH, SOL)...',
    '搜索币对或交易所 (如 ETH、OKX)...': 'Search pair or exchange (e.g. ETH, OKX)...',
    '搜索币对，例如 BTC 或 ARB...': 'Search pair (e.g. BTC or ARB)...',
    '搜索币对 (如 BTC、ARB、XRP)...': 'Search pair (e.g. BTC, ARB, XRP)...',
    '模拟盘无需填写': 'Leave blank in Paper mode',
    '仅欧易 OKX 需填写': 'Required for OKX only'
};

const STATIC_TEXT_EN = {
    '配置版本:': 'Config Ver:',
    '行情省流:': 'WS Saved:',
    '运行时间:': 'Uptime:',
    '实时连接正常': 'WS Connected',
    '当前模式: 模拟盘': 'Mode: Paper Sim',
    '行情源: 自动混合': 'Feed: Hybrid Auto',
    '当前身份: 超级管理员 (全部权限)': 'Role: SuperAdmin (Full Control)',
    '当前身份: 风控总监 (管风控红线)': 'Role: RiskOfficer (Risk Ceilings)',
    '当前身份: 交易操作员 (管币对/策略)': 'Role: QuantOperator (Pairs & Strategies)',
    '当前身份: 只读观察员 (仅可查看)': 'Role: Viewer (Read-Only)',
    '深色外观': 'Dark Mode',
    '浅色外观': 'Light Mode',
    '暂停自动下单': 'Pause Auto-Exec',
    '恢复自动下单': 'Resume Auto-Exec',
    '紧急停机': 'Kill Switch',
    '模拟演练工具 ▾': 'Sim Drills ▾',
    '收起演练工具 ▴': 'Hide Drills ▴',
    '去后台配币对与策略 →': 'Configure Pairs & Strategies →',
    '全局紧急风控停机已开启，系统已停止一切自动下单。': 'Emergency Circuit Breaker Active — All automated order submission halted.',
    '解除停机恢复运行': 'Reset Breaker & Resume',
    '模拟盘场景演练工具': 'Paper Mode Scenario Drills',
    '（仅在模拟盘下生效：一键触发套利机会、单边失败应急平仓或假差价风控拦截）': '(Paper Mode only: inject live arbitrage spreads, single-leg rollback drills, or fake-spread traps)',
    '模拟跨所搬砖 (ETH)': 'Inject Spatial Spread (ETH)',
    '模拟高费率吃息 (SOL)': 'Inject High Funding (SOL)',
    '模拟三角循环 (ETH/BTC)': 'Inject Triangular Cycle (ETH/BTC)',
    '模拟小所插针狙击 (SOL)': 'Inject Wick Snipe (SOL)',
    '测试单边失败自动平仓': 'Drill Single-Leg Rollback',
    '测试假差价陷阱拦截': 'Drill Fake-Spread Trap',
    '总资产净值（含跨所提币在途）': 'Total Protected NAV (Incl. In-Flight)',
    '在途保护': 'NAV Protected',
    '累计落袋净利润（已扣全部费用）': 'Cumulative Net Realized PnL (After Fees)',
    '实收净利': 'Net Realized',
    '交易胜率与盈亏比': 'Win Rate & Profit Factor',
    '成交质量': 'Fill Quality',
    '信号 50 毫秒存活率': '50ms Alpha Survival Rate',
    '手速优势': 'Latency Edge',
    '双边成功成交 / 异常自动平仓': 'Dual-Leg Fills / Auto-Unwinds',
    '执行可靠性': 'Execution SLA',
    '今日最大回撤 / 停机安全水位': 'Daily Max Drawdown / Kill-Switch Buffer',
    '水位安全': 'Buffer Safe',
    '累计净利润增长曲线 (USD)': 'Cumulative Net Realized PnL Curve (USD)',
    '运行中的套利策略看板': 'Active Arbitrage Strategy Instances',
    '管理策略 →': 'Manage Strategies →',
    '策略名称与覆盖币对': 'Strategy Instance & Symbols',
    '运行阶段': 'Lifecycle Stage',
    '成交 / 试跑': 'Fills / Shadow',
    '累计净盈亏': 'Net Realized PnL',
    '最新捕捉到的净赚钱套利信号': 'Latest Executable Net-Positive Arbitrage Signals',
    '查看全部机会与分类筛选 →': 'View All Signals & Filters →',
    '发现时间': 'Time',
    '套利类型': 'Archetype',
    '买卖执行路径': 'Execution Route',
    '买卖执行路径说明': 'Execution Route Summary',
    '毛差价': 'Gross Edge',
    '盘口毛差价': 'Gross Spread',
    '双边手续费': 'Est. Fees',
    '净赚比例': 'Net Edge',
    '扣费净赚比例': 'Net Edge (After Fees)',
    '建议本金': 'Notional',
    '投入本金': 'Notional',
    '预计净赚': 'Est. Net Profit',
    '预计落袋净赚': 'Expected Net Profit',
    '全部机会': 'All Signals',
    '跨所现货搬砖': 'Cross-CEX Spatial',
    '期现吃资金费': 'Funding Carry',
    '单所三角循环': 'Triangular Cycle',
    '插针脱钩狙击': 'Wick Dislocation',
    '6. 插针脱钩狙击': '6. Wick Sniper',
    '策略详解：这 6 种策略到底是怎么赚钱的？': 'Strategy Guide: How Each of the 6 Arbitrage Strategies Works',
    '一致性哈希策略分片数': 'Consistent-Hash Strategy Shards',
    'O(1) 倒排索引冗余扫描裁剪率': 'O(1) Inverted Index Scan Pruning',
    '拒绝全量轮询': 'Zero Full-Scan',
    '仅唤醒发生盘口变动的币对所属分片与策略': 'Wakes strictly the owning shard & bound strategies per dirty tick',
    '洪峰背压自动合并旧行情数': 'Burst Backpressure Conflated Ticks',
    '零队列积压': 'Zero Queue Lag',
    'ArbitrageOS v2.0 四大解耦运行平面健康监控': 'ArbitrageOS v2.0 4-Plane Decoupled Runtime Topology',
    '去后台扩缩分片与 500 币对压测 →': 'Resize Shards & Run 500-Pair Stress Benchmark →',
    '各一致性哈希 Worker 分片实时吞吐与合并监控': 'Partitioned Shard Worker Throughput & Conflation Telemetry',
    '分片编号': 'Shard ID',
    '分配币对': 'Assigned Pairs',
    '当前待扫脏币对': 'Pending Dirty',
    '已处理批次': 'Batches',
    '自动合并旧Tick': 'Conflated Ticks',
    '单批耗时 (当前/峰值)': 'Batch Latency (Last/Max)',
    '单策略故障隔离沙箱 (catch_unwind) 与微秒耗时看门狗': 'Per-Strategy Fault Sandbox (catch_unwind) & Microsecond Watchdog',
    '策略引擎沙箱': 'Strategy Sandbox',
    '健康状态': 'Sandbox Status',
    '累计计算': 'Evals',
    '拦截崩溃': 'Panics Caught',
    '耗时 (当前 / 峰值)': 'Eval Time (Last / Max)',
    '一、在线弹性调整策略计算分片数（零停机热重分片）': '1. Online Hot-Resize Strategy Worker Shards (Zero-Downtime Repartition)',
    '策略 Worker 一致性哈希分片核数 (1 ~ 32)': 'Consistent-Hash Worker Shard Count (1 ~ 32)',
    '2 个分片（轻量双核云服务器）': '2 Shards (2-vCPU Light Cloud VM)',
    '4 个分片（标准 4~8 核推荐）': '4 Shards (Recommended 4-8 Core Standard)',
    '8 个分片（高频 150~300 币对）': '8 Shards (High-Freq 150-300 Pairs)',
    '12 个分片（重度 300~500 币对）': '12 Shards (Heavy 300-500 Pairs)',
    '16 个分片（机构级专用裸金属）': '16 Shards (Dedicated Bare-Metal Server)',
    '按基础币种哈希路由，保证同一币种与三角环路落入同一分片，无跨线程锁竞争。': 'FNV-1a base-asset hashing routes same-asset & triangular legs to one shard with zero cross-shard lock contention.',
    '异步落盘与前端零锁广播状态': 'Async Write-Behind WAL & RCU Zero-Lock UI Broadcast',
    '立即在线热重分片': 'Hot-Resize Shards Now',
    '二、高并发极限压测实验室（实测多币对 × 多策略洪峰吞吐）': '2. High-Concurrency Stress Lab (Benchmark Multi-Pair × Multi-Strategy Bursts)',
    '模拟同时监控币对数': 'Simulated Active Trading Pairs',
    '并发运行策略实例数': 'Concurrent Strategy Instances',
    '压测分片核数': 'Benchmark Worker Shards',
    '突发注入行情洪峰条数': 'Injected Burst Market Ticks',
    '一键运行 500 币对 × 60 策略洪峰压测': 'Run 500-Pair × 60-Strategy Burst Benchmark',
    '三、单策略故障隔离沙箱 (catch_unwind) 与微秒级 SLA 看门狗': '3. Per-Strategy Panic Sandbox (std::panic::catch_unwind) & Microsecond SLA Watchdog',
    '任一策略就算发生代码崩溃 (Panic) 或卡死，也会被瞬间单独隔离，绝不连累其他策略和主程序！': 'If any strategy panics or breaches its latency budget, it is instantly quarantined alone — zero crash impact on sibling strategies!',
    '策略沙箱 ID': 'Sandbox ID',
    '策略引擎名称': 'Strategy Engine',
    '运行状态': 'Health Status',
    '累计安全执行': 'Safe Evals',
    '捕获崩溃次数': 'Panics Caught',
    '超时告警': 'SLA Breaches',
    '单次耗时 (当前 / 峰值 / 预算)': 'Latency (Last / Max / SLA)',
    '最近异常信息': 'Last Caught Fault',
    '容灾演练与操作': 'Fault Drill & Recovery',
    '四、各一致性哈希 Worker 分片信箱负载与最新行情合并明细': '4. Partitioned Shard Conflation Mailboxes & Queue Backpressure',
    '分片 ID': 'Shard ID',
    '负责币对数': 'Owned Pairs',
    '当前待处理队列': 'Pending Dirty',
    '累计排空批次': 'Drained Batches',
    '累计评估行情': 'Evaluated Ticks',
    '自动合并丢弃过时旧行情': 'Coalesced Stale Ticks',
    '最近单批耗时': 'Last Batch µs',
    '历史峰值耗时': 'Peak Batch µs',
    '模拟触发一条差价信号': 'Inject Spatial Signal',
    '永续合约资金费率与年化收益排行': 'Perpetual Funding Rate & Annualized Yield Leaderboard',
    '年化 > 25% 自动高亮提示期现吃息机会': 'Auto-highlights Cash & Carry opportunities > 25% APR',
    '模拟高费率行情 (SOL)': 'Simulate High Funding (SOL)',
    '交易币对': 'Trading Pair',
    '交易所': 'Exchange',
    '单次资金费率': 'Funding Rate',
    '折合年化收益 (APR)': 'Implied Annual Yield (APR)',
    '合约标记价格': 'Mark Price',
    '数据源': 'Feed Source',
    '各交易所实时买卖盘口对比': 'Live Multi-Exchange Spot & Perp Orderbook Matrix',
    '全部市场': 'All Markets',
    '仅看现货': 'Spot Only',
    '仅看永续合约': 'Perp Only',
    '市场类型': 'Instrument',
    '买一价 (Bid)': 'Best Bid',
    '卖一价 (Ask)': 'Best Ask',
    '盘口内点差': 'Book Spread',
    '买盘前档挂单额': 'Top Bid Depth',
    '卖盘前档挂单额': 'Top Ask Depth',
    '当前活跃订阅行情流': 'Active Subscribed Streams',
    '按需订阅': 'On-Demand',
    '仅订阅已启用币对与策略所需的盘口': 'Subscribes strictly to enabled pairs & active strategies',
    '已自动退订闲置频道': 'Auto-Pruned Idle Topics',
    '零浪费': 'Zero Waste',
    '后台停用币对后立即自动释放连接': 'Immediately frees WS streams when a pair is disabled',
    '已为服务器节省流量带宽': 'Server Bandwidth Saved',
    '省流加速': 'Bandwidth Saved',
    'WebSocket 连接池分片负载明细': 'WebSocket Connection Shard Pool & Load Topology',
    '去后台调整盘口深度档位 →': 'Configure Depth Tiers →',
    '连接分片编号': 'Shard ID',
    '所属交易所': 'Exchange',
    '连接负载占比': 'Shard Load',
    '已承载频道 / 单连接上限': 'Streams / Shard Cap',
    '预估实时带宽': 'Est. Bandwidth',
    '当前承载频道示例': 'Sample Active Channels',
    '当前持仓中的期现对冲仓位': 'Open Delta-Neutral Cash & Carry Positions',
    '模拟新建一笔期现仓位': 'Open Demo Carry Position',
    '模拟结算一次资金费利息': 'Settle 8h Funding Cycle',
    '交易所 / 币对': 'Venue / Pair',
    '状态': 'Status',
    '持仓规模': 'Position Size',
    '杠杆 / 保证金率': 'Lev / Margin',
    '距强平安全距离': 'Dist. to Liq',
    'ADL 队列灯': 'ADL Queue',
    '回本天数': 'Breakeven',
    '当前年化': 'Current APR',
    '已收利息': 'Accrued Funding',
    '总净利': 'Net PnL',
    '操作': 'Actions',
    '历史成交与异常自动平仓对账单': 'Historical Execution & Auto-Rollback Blotter',
    '全部记录': 'All Trades',
    '双边成功成交': 'Dual-Leg Filled',
    '单边失败已自动平仓': 'Auto-Unwound',
    '导出 Excel / CSV 对账单': 'Export CSV Blotter',
    '成交时间': 'Timestamp',
    '策略类型': 'Archetype',
    '执行结果': 'Status',
    '交易路径详情': 'Execution Summary',
    '成交本金': 'Notional',
    '实际落袋净盈亏': 'Realized Net PnL',
    '执行耗时': 'Latency',
    '零散碎币余额归集（满 $5 可一键换回 USDT）': 'Residual Coin Dust Sweeper (>= $5 Sweepable to USDT)',
    '一键把碎币换成 USDT': 'Sweep Dust to USDT',
    '币种': 'Asset',
    '碎币数量': 'Dust Qty',
    '折合美元': 'Est. USD',
    '归集状态': 'Sweep Status',
    '自动识别的单所三角套利闭环': 'Auto-Discovered Single-Venue Triangular Cycles',
    '闭环编号': 'Cycle ID',
    '计价本金': 'Quote Asset',
    '第 1 步换币': 'Leg 1',
    '第 2 步过渡': 'Leg 2 (Cross)',
    '第 3 步回本金': 'Leg 3 (Exit)',
    '收益与成本构成账单（每一分钱怎么赚、怎么扣的一目了然）': 'PnL Waterfall Attribution (Gross Alpha vs. Execution Costs)',
    '多维净利润贡献榜': 'Multi-Dimensional Net PnL Attribution',
    '全部维度': 'All Dimensions',
    '按策略': 'By Strategy',
    '按币对': 'By Pair',
    '按交易所': 'By Exchange',
    '统计维度': 'Dimension',
    '名称': 'Name',
    '累计净盈亏 (USD)': 'Net Realized PnL (USD)',
    '信号 50 毫秒 / 150 毫秒后差价存活率实测': '50ms / 150ms Post-Signal Spread Decay Benchmarks',
    '套利路径': 'Route Key',
    '发现时净利': 'Initial Edge',
    '50ms 后残余': 'After 50ms',
    '150ms 后残余': 'After 150ms',
    '实测评估': 'Verdict',
    '极端行情三大自动保护盾（全天候防假差价陷阱、稳定币脱锚与单所故障）': 'Active Black-Swan Defense Shields (24/7 Fake-Spread, Depeg & Venue Fault Guards)',
    '风控自动拦截拒单记录': 'Automated Pre-Trade Risk Rejections',
    '测试触发一次假差价拦截': 'Test Fake-Spread Rejection',
    '拦截时间': 'Timestamp',
    '涉及路径': 'Route Key',
    '拦截原因说明': 'Rejection Reason',
    '系统安全通知与告警历史': 'Security & Risk Alert Feed',
    '全部标为已读': 'Acknowledge All',
    '时间': 'Time',
    '级别': 'Severity',
    '事件标题': 'Alert Title',
    '详细说明': 'Details',
    '第 1 步 · 配置交易所账号': 'Step 1 · Exchange Accounts',
    '添加 Binance / OKX / Bybit 账户': 'Bind Binance / OKX / Bybit Vault',
    '设置您使用的是模拟盘还是实盘 API Key、普通账户还是统一保证金账户 (UTA)，以及您的手续费折扣。': 'Configure Paper/Testnet/Mainnet mode, Classic vs. Unified Trading Account (UTA), and VIP fee tiers.',
    '去配置交易所账户 →': 'Configure Accounts →',
    '第 2 步 · 选择套利币对与深度': 'Step 2 · Pairs & Market Depth',
    '决定只跑哪些币、用哪些交易所': 'Choose Active Pairs, Venues & Depth',
    '比如设置 BTC 只用一档极速行情、ARB 山寨币只在币安和 Bybit 之间跑并用 20 档深度防滑点。没开启的币自动不订阅。': 'e.g., Run BTC on BBO fast feed and ARB across Binance/Bybit on L2 Top-20 depth. Idle pairs auto-unsubscribe.',
    '去设置套利币对 →': 'Configure Pair Rules →',
    '第 3 步 · 选择并启动套利策略': 'Step 3 · Launch Arbitrage Strategies',
    '开启搬砖 / 吃资金费率 / 三角套利': 'Stage Spatial / Funding / Triangular Bots',
    '支持一键套用成熟模板。建议新策略先选「模拟试跑（只算收益不真下单）」，观察赚钱后再切「正式运行」。': 'Instantiate institutional presets in 1 click. Start in Shadow Paper mode before promoting to Production Live.',
    '去管理套利策略 →': 'Manage Strategies →',
    '常用套利方案模板（点击即可一键添加到您的策略列表中）': 'Institutional Strategy Preset Marketplace (1-Click Instantiate)',
    '全部交易所': 'All Exchanges',
    '仅看 Binance (币安)': 'Binance Only',
    '仅看 OKX (欧易)': 'OKX Only',
    '仅看 Bybit': 'Bybit Only',
    '+ 新增交易所账户': '+ Add Exchange Account',
    '账户标识': 'Account ID',
    '账户名称 / 交易所': 'Label / Exchange',
    '当前环境': 'Environment',
    '账户模式': 'Margin Mode',
    '手续费优惠说明': 'Fee Tier & Token Discount',
    '现货手续费 (挂单/吃单)': 'Spot Fee (Maker/Taker)',
    '合约吃单费': 'Perp Taker Fee',
    '网络与时间同步': 'Health & Clock Sync',
    '第一步：选择全局默认盘口行情深度（点击卡片选择）': 'Step 1: Select Global Default Orderbook Depth Tier (Click Card to Select)',
    '1. 一档买一卖一极速行情 (BBO)': '1. Top-of-Book Best Bid/Offer (BBO)',
    '延迟最低 · 最省流量': 'Lowest Latency · Ultra-Light',
    '只接收最优买一价和卖一价。无需任何交易所高阶 L2 权限，适合 BTC、ETH 等盘口极厚的主流币小额快速套利。': 'Streams best bid & ask only. Requires zero VIP L2 permissions; ideal for ultra-fast BTC & ETH execution.',
    '2. 5 档买卖盘口深度 (L2-5档)': '2. 5-Level Orderbook Depth (L2 Top-5)',
    '日常默认推荐': 'Recommended Default',
    '所有交易所均免费开放。系统会综合前 5 档挂单数量计算真实成交均价，防止买一量不够导致滑点亏钱。': 'Free across all venues. Sweeps 5 book levels to compute true VWAP fill prices and prevent top-level slippage.',
    '3. 20 档买卖盘口深度 (L2-20档)': '3. 20-Level Orderbook Depth (L2 Top-20)',
    '山寨币 / 中大额推荐': 'Best for Altcoins & Larger Size',
    '适合挂单较薄的山寨币（如 ARB、XRP、DOGE）或单笔金额较大的订单，精准测算吃单深度。': 'Ideal for thinner altcoin books (ARB, XRP, DOGE) or larger ticket sizes requiring deep VWAP sweep protection.',
    '4. 50 档本地增量订单簿 (L2-50档)': '4. 50-Level Incremental Orderbook (L2-50)',
    '大资金专线模式': 'Institutional Colocation Mode',
    '在本地内存实时拼接 50 档深度并校验丢包序号（丢包自动重连校准），带宽消耗较高，适合云服务器专线环境。': 'Maintains local 50-level delta orderbooks with sequence gap validation & auto-resync; suited for dedicated cloud servers.',
    '行情推送速度': 'WebSocket Push Frequency',
    '实时极速推送 (有变动立即推送)': 'Real-Time Tick-by-Tick (Immediate)',
    '每 100 毫秒推送一次 (标准推荐)': 'Every 100ms (Balanced Default)',
    '每 1 秒推送一次 (低配服务器省流模式)': 'Every 1000ms (Low-Bandwidth Mode)',
    '100毫秒兼顾低延迟与 CPU 占用，适合绝大多数套利场景。': '100ms balances sub-frame responsiveness with low CPU overhead across multi-pair feeds.',
    '单条连接最多订阅频道数': 'Max Channels per WS Shard',
    '超过此数量时，系统会自动新建第 2、第 3 条连接分摊压力，防止被交易所断开。': 'Automatically spawns additional WS connection shards above this cap to avoid exchange disconnects.',
    '每次发送订阅指令包含几个币对': 'Topics per SUBSCRIBE Batch Frame',
    '建议保持 10（Bybit 官方规定单次订阅请求不能超过 10 个）。': 'Keep at 10 (enforces Bybit V5 max 10 args per subscription control frame).',
    '保存行情订阅设置': 'Save Subscription Settings',
    '当前系统实际正在订阅的交易所频道清单（未启用的币对已自动退订）': 'Active Native Exchange Subscription Channels (Disabled Pairs Auto-Unsubscribed)',
    '币对': 'Trading Pair',
    '现货/合约': 'Instrument',
    '采用的深度档位': 'Active Depth Tier',
    '实际发送给交易所的频道名': 'Native Exchange WS Channel',
    '从交易所官网同步最新精度规则': 'Sync Live Exchange Precision Specs',
    '最小价格变动': 'Price Tick',
    '最小数量单位': 'Lot Step',
    '每张合约面值': 'Contract Multiplier',
    '最低下单金额': 'Min Notional',
    '资金费结算间隔': 'Funding Interval',
    '充币/提币状态': 'Wallet Status',
    '全部状态': 'All Statuses',
    '仅看已启用': 'Enabled Only',
    '仅看已停用': 'Disabled Only',
    '+ 新增套利币对': '+ Add Pair Rule',
    '启用开关': 'Active Toggle',
    '分类': 'Category',
    '允许套利的现货账户': 'Allowed Spot Accounts',
    '允许套利的合约账户': 'Allowed Perp Accounts',
    '采用行情深度': 'Depth Tier',
    '最低净利要求': 'Min Net Edge',
    '单笔金额上限': 'Max Order USD',
    '禁止交易方向': 'Blocked Directions',
    '当前已配置的策略列表': 'Configured Strategy Instances',
    '新策略建议先「模拟试跑」，确认赚钱后再切「正式运行」': 'Start new strategies in Shadow Paper mode before promoting to Production Live',
    'ⓘ 策略详解说明': 'ⓘ Strategy Guide',
    '+ 从模板添加策略': '+ Add from Preset',
    '策略名称': 'Strategy Instance',
    '当前运行阶段': 'Lifecycle Stage',
    '监控套利币对': 'Assigned Pairs',
    '单笔下单额': 'Order Size',
    '信号存活率': '50ms Survival',
    '策略模拟回测（测算在您的网络延迟和手续费下能否赚钱）': 'Latency-Aware Event Backtester (Simulate RTT Decay & Fee Schedule)',
    '测试交易币对': 'Target Trading Pair',
    '选择策略交易方式': 'Strategy Execution Mode',
    '跨所双边同时吃单 (速度快，付双边吃单手续费)': 'Cross-CEX Taker-Taker (Fastest IOC, Dual Taker Fees)',
    '一所先挂单、成交后另一所对冲 (省手续费/享返佣)': 'Cross-CEX Maker-Taker (Passive Maker Rebate + IOC Hedge)',
    '服务器到交易所网络延迟 (毫秒)': 'Server-to-Exchange RTT Latency (ms)',
    '东京/香港/新加坡云服务器一般为 5~25 毫秒。': 'Tokyo / HK / Singapore cloud instances typically measure 5~25 ms.',
    '最低净利润门槛 (bps，万分之几)': 'Min Net Profit Threshold (bps)',
    '4 bps = 万分之 4 (0.04%) 净利润。': '4 bps = 0.04% net edge after all fees.',
    '单边交易手续费 (bps)': 'Single-Leg Fee Rate (bps)',
    '7.5 bps = 0.075%（如币安使用 BNB 抵扣后的现货吃单费率）。': '7.5 bps = 0.075% (e.g., Binance Spot Taker with BNB discount).',
    '模拟回放行情次数': 'Replay Tick Sample Count',
    '开始运行回测': 'Run Simulation Backtest',
    '点击上方【开始运行回测】查看成交笔数、因网络延迟错失的订单数、胜率与预计净收益。': 'Click [Run Simulation Backtest] above to inspect executed trades, latency-missed signals, win rate, and net PnL.',
    '发起跨交易所资金调拨': 'Initiate Protected Cross-Exchange Capital Transfer',
    '从哪个交易所转出': 'Source Exchange',
    '转入到哪个交易所': 'Destination Exchange',
    '划转币种': 'Transfer Asset',
    '划转数量': 'Amount',
    '系统将自动匹配双端开放且手续费最低的转账网络。': 'Automatically routes via the lowest-fee open blockchain across both exchanges.',
    '提交跨所资金划转': 'Submit Protected Transfer',
    '跨所划转在途记录与账户余额核对': 'In-Flight Cross-Chain Transfers & Ledger Reconciliation',
    '核对本地账本与交易所余额是否一致': 'Reconcile Exchange Balances',
    '单号': 'Tx ID',
    '币种与区块链网络': 'Asset & Chain',
    '划转方向': 'Direction',
    '转出数量': 'Gross Amount',
    '链上提币费': 'Chain Fee',
    '实际到账数量': 'Net Arrival',
    '当前状态': 'Status',
    '各币种现货库存与合约保值空单覆盖表': 'Aggregate Spot Working Inventory & 1x Perp Short Hedge Coverage',
    '一键开启 100% 底仓保值对冲': 'Sync 100% Base-Inventory Hedge',
    '关闭底仓对冲': 'Close Macro Hedge',
    '全部交易所现货总库存': 'Total Spot Inventory',
    '已开立保值合约空单': 'Macro Perp Short Qty',
    '未对冲风险敞口 ($)': 'Unhedged Beta ($)',
    '保值覆盖率': 'Hedge Coverage',
    '一、日常交易风控限额（交易员可在最高红线范围内调整）': '1. Operational Risk Limits (Adjustable by QuantOperator within Master Ceilings)',
    '单笔订单最大金额 (USD)': 'Max Single-Order Notional (USD)',
    '超过此金额的套利单会被自动拦截。': 'Orders exceeding this notional are blocked pre-trade.',
    '合约总持仓金额上限 (USD)': 'Max Total Exposure Notional (USD)',
    '所有期现对冲仓位加起来不能超过此金额。': 'Aggregate hedged derivatives exposure cap.',
    '每日最大亏损自动停机线 (USD)': 'Daily Max Drawdown Kill-Switch (USD)',
    '当日累计回撤达到该金额时，系统立即自动熔断停机保护本金。': 'Automatically trips global circuit breaker if intraday drawdown hits this threshold.',
    '行情过期超时限制 (毫秒)': 'Max Orderbook Staleness (ms)',
    '若某交易所超过 8 秒没推新价格，禁止在该所下单。': 'Blocks execution on any venue whose WebSocket book is older than this threshold.',
    '连续下单失败自动停机次数': 'Max Consecutive Leg Failures',
    '连续出现单边拒单达到此次数立即停机排查。': 'Trips circuit breaker after N consecutive rejected legs.',
    '同一路径重复下单间隔 (毫秒)': 'Per-Route Cooldown (ms)',
    '防止在同一毫秒对同一盘口重复发单。': 'Prevents duplicate firing on the same orderbook snapshot.',
    '保存日常风控设置': 'Save Operational Risk Limits',
    '二、风控总监最高安全红线与黑天鹅保护（仅「风控总监 / 超级管理员」可修改）': '2. RiskOfficer Master Ceilings & Black-Swan Guards (RiskOfficer / SuperAdmin Only)',
    '临时隔离/恢复 Bybit 交易所': 'Toggle Bybit Fault Isolation',
    '单笔金额绝对上限红线 ($)': 'Hard Order Notional Ceiling ($)',
    '交易操作员在上方填写的单笔金额绝不能超过此红线。': 'QuantOperators receive HTTP 403 if operational limits exceed this hard ceiling.',
    '总持仓绝对上限红线 ($)': 'Hard Total Exposure Ceiling ($)',
    '单日亏损绝对红线 ($)': 'Hard Daily Drawdown Ceiling ($)',
    '异常假差价拦截上限 (bps)': 'Fake-Spread Trap Ceiling (bps)',
    '150 bps = 1.5%。跨所现货差价超过 1.5% 通常是某所暂停充提导致的假差价，自动拒单防被套。': '150 bps = 1.50%. Rejects suspicious cross-venue spreads caused by suspended wallets.',
    '稳定币脱锚停机线 (bps)': 'Stablecoin Depeg Breaker (bps)',
    'USDC/FDUSD 偏离 1 美元超过 0.35% 时立即停止交易。': 'Halts trading immediately if USDC/USDT or FDUSD/USDT deviates > 0.35% from $1.00.',
    '极端插针波动保护阈值 (bps/秒)': 'Flash-Volatility Toxicity Guard (bps/s)',
    '行情每秒剧烈跳动超限时自动暂停挂单。': 'Pauses entry during extreme flash-crash tick velocity.',
    '保存最高安全红线': 'Save Master Risk Ceilings',
    '飞书 / Telegram / Slack 机器人告警通知配置': 'Feishu / Telegram / Slack Webhook Alert Channels',
    '发送一条测试通知': 'Send Test Webhook',
    '飞书 (Feishu / Lark) 群机器人 Webhook 地址': 'Feishu / Lark Bot Webhook URL',
    'Slack 频道 Webhook 地址': 'Slack Incoming Webhook URL',
    'Telegram 机器人 Token': 'Telegram Bot Token',
    'Telegram 接收消息 Chat ID': 'Telegram Target Chat ID',
    '发生单边失败自动回滚时通知我': 'Notify on single-leg failure & emergency rollback',
    '触发风控熔断停机时紧急通知我': 'Notify on global risk circuit breaker trip',
    '跨所余额严重失衡需要划转时提醒我': 'Notify when cross-exchange inventory skew requires rebalancing',
    '保存通知设置': 'Save Alert Settings',
    '四级岗位权限对照说明表': '4-Tier Enterprise RBAC Permission Matrix',
    '角色名称': 'RBAC Role',
    '适用人员': 'Target Persona',
    '查看实时行情与报表': 'View Desk & Analytics',
    '配置套利币对与策略参数': 'Configure Pairs & Strategies',
    '修改最高风控红线': 'Modify Master Risk Ceilings',
    '添加/修改交易所 API 私钥': 'Manage AES-256 API Keys',
    '系统负责人 / 老板': 'Desk Principal / System Owner',
    '独立风控专员': 'Independent Risk Manager',
    '日常盯盘交易员': 'Execution Quant / Trader',
    '财务对账 / 股东查看': 'Finance / External Auditor',
    '✓ 允许': '✓ Allowed',
    '✓ 允许 (受红线约束)': '✓ Allowed (Ceiling-Bounded)',
    '✕ 禁止': '✕ Denied',
    '✕ 禁止突破红线': '✕ Denied (HTTP 403)',
    '✕ 禁止任何修改': '✕ Read-Only',
    '系统内置后台账号列表': 'Provisioned Operator Accounts',
    '登录账号': 'Username',
    '姓名 / 岗位': 'Display Name',
    '所属角色': 'Assigned Role',
    '账号状态': 'Status',
    '配置修改历史备份（改错参数可随时点「恢复此版本」一键还原）': 'SQLite Configuration Version Snapshots (1-Click Point-in-Time Rollback)',
    '恢复出厂默认配置': 'Reset Factory Defaults',
    '版本号': 'Version',
    '保存时间': 'Timestamp',
    '修改人': 'Actor',
    '修改内容说明': 'Change Summary',
    '后台操作审计日志（记录每一次后台操作行为）': 'Immutable Admin Audit Trail',
    '操作人': 'Actor',
    '配置版本': 'Config Ver',
    '所属菜单': 'Category',
    '操作动作': 'Action',
    '详细变更记录': 'Audit Summary',
    '编辑套利币对规则': 'Edit Trading Pair Routing Rule',
    '✕ 关闭': '✕ Close',
    '取消': 'Cancel',
    '保存币对规则': 'Save Pair Rule',
    '配置交易所账户': 'Configure Exchange Account',
    '保存账户设置': 'Save Account',
    '编辑套利策略参数': 'Edit Strategy Instance Parameters',
    'ⓘ 查看该策略说明': 'ⓘ View Strategy Guide',
    '保存策略配置': 'Save Strategy',
    '策略详解：这 5 种策略到底是怎么赚钱的？': 'Strategy Guide: How Each of the 5 Arbitrage Strategies Works',
    '1. 跨所现货搬砖': '1. Cross-CEX Taker',
    '2. 跨所挂单搬砖': '2. Maker-Taker Rebate',
    '3. 期现套利吃利息': '3. Funding Carry',
    '4. 单所三角套利': '4. Triangular Cycle',
    '5. 平衡仓位与刷VIP': '5. Rebalance & VIP',
    '看明白了，关闭': 'Got It, Close',
    // v3.0 Distributed Worker Fleet & Strategy Scheduler static strings
    '在线 arb-worker 交易节点': 'Online arb-worker Execution Nodes',
    '自动心跳上报': 'Auto Heartbeat',
    '防脑裂租约锁与自动漂移': 'Split-Brain Fencing Lease & Auto-Failover',
    '自动故障转移已开启': 'Auto-Failover Enabled',
    '自动故障转移已关闭': 'Auto-Failover Disabled',
    '单调递增 Lease Epoch 杜绝断网双节点重复发单': 'Monotonic Lease Epoch mathematically prevents duplicate orders during partitions',
    '跨节点全局敞口配额使用': 'Cluster-Wide Sliced Exposure Quota Usage',
    '额度动态切分': 'Dynamic Quota Slicing',
    '各机房 arb-worker 执行节点实时心跳、交易所网络延迟与承载策略': 'Multi-Region arb-worker Nodes: Heartbeats, Exchange RTTs & Leased Strategies',
    '去管理后台分配策略到节点 →': 'Schedule Strategies onto Workers →',
    '执行节点 ID / 机房': 'Worker Node ID / Region',
    '状态': 'Status',
    '防脑裂租约代次': 'Fencing Epoch',
    '各交易所实测 RTT 延迟': 'Measured Exchange RTTs',
    'CPU / 分片核': 'CPU / Shards',
    '分摊敞口配额': 'Sliced Exposure Cap',
    '当前承载策略实例': 'Leased Strategy Instances',
    '成交 / 净盈亏': 'Fills / Net PnL',
    '最近节点故障自动漂移与策略热迁移记录': 'Recent Dead-Node Auto-Failover & Live Strategy Migration Trail',
    '发生时间': 'Timestamp',
    '原执行节点 → 新接管节点': 'Source Worker → Target Worker',
    '新租约代次': 'New Fencing Epoch',
    '迁移触发原因': 'Trigger Reason',
    '一、已注册在线 arb-worker 交易执行节点集群': '1. Registered Autonomous arb-worker Execution Fleet',
    '开启节点宕机自动故障漂移 (Auto-Failover · 10s 租约锁)': 'Enable Dead-Node Auto-Failover (10s Fencing Lease TTL)',
    '节点 ID / 所在机房': 'Worker ID / Region & Zone',
    '监听地址': 'Endpoint',
    '节点状态': 'Node Status',
    '租约代次': 'Lease Epoch',
    '交易所实测 RTT 延迟': 'Measured Exchange RTT Probes',
    'CPU / 内存 / 分片': 'CPU / RAM / Shards',
    '动态切分敞口上限': 'Sliced Exposure Quota',
    '已分配策略数': 'Leased Strategies',
    '节点运维与容灾演练': 'Maintenance Drain & Failover Drill',
    '二、策略 → 执行节点可视化分配与热迁移调度表': '2. Strategy → Worker Placement & Live Migration Matrix',
    '可指定任意策略固定跑在某台机器上，或交由系统按「离目标交易所延迟最低 / 负载最轻」自动分配': 'Pin any strategy to a specific host or auto-schedule via Lowest Exchange RTT Affinity / Least-Loaded balancing',
    '主亲和交易所': 'Primary Venue Affinity',
    '当前运行节点': 'Active Leased Worker',
    '防脑裂租约 Epoch': 'Fencing Lease Epoch',
    '选择分配调度策略': 'Placement Policy',
    '指定目标执行节点': 'Target Execution Worker',
    '三、节点宕机自动漂移与在线热迁移审计流水': '3. Immutable Auto-Failover & Live Lease Migration Audit Log',
    '策略实例': 'Strategy Instance',
    '迁出节点 → 接管节点': 'Evicted / Drained → New Owner',
    '新 Fencing Epoch': 'New Fencing Epoch',
    '触发原因': 'Migration Trigger'
};

function applyStaticDomTranslation() {
    document.documentElement.lang = isEn() ? 'en' : 'zh-CN';
    document.title = isEn()
        ? 'ArbitrageOS v3.0 — Separated Observation Desk & Distributed Worker Fleet Admin Console'
        : 'ArbitrageOS v3.0 — 前后端分离量化观测端 & 分布式节点调度后台';

    // 1. Translate callout banners cleanly while preserving HTML formatting
    document.querySelectorAll('.help-callout').forEach(el => {
        if (el._origZhHtml === undefined) {
            el._origZhHtml = el.innerHTML;
        }
        if (!isEn()) {
            if (el.innerHTML !== el._origZhHtml) el.innerHTML = el._origZhHtml;
            return;
        }
        for (const [zhKey, enHtml] of CALLOUT_EN_MAP) {
            if (el._origZhHtml.includes(zhKey)) {
                if (el.innerHTML !== enHtml) el.innerHTML = enHtml;
                break;
            }
        }
    });

    // 2. Translate placeholder & title attributes
    document.querySelectorAll('[placeholder],[title]').forEach(el => {
        if (el.hasAttribute('placeholder')) {
            if (el._origPh === undefined) el._origPh = el.getAttribute('placeholder');
            const target = isEn() ? (STATIC_ATTR_EN[el._origPh] || el._origPh) : el._origPh;
            if (el.getAttribute('placeholder') !== target) el.setAttribute('placeholder', target);
        }
        if (el.hasAttribute('title')) {
            if (el._origTitle === undefined) el._origTitle = el.getAttribute('title');
            const target = isEn() ? (STATIC_ATTR_EN[el._origTitle] || el._origTitle) : el._origTitle;
            if (el.getAttribute('title') !== target) el.setAttribute('title', target);
        }
    });

    // 3. Walk static text nodes without disturbing dynamic element IDs or event listeners
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, null);
    let node;
    while ((node = walker.nextNode())) {
        const pTag = node.parentElement?.tagName;
        if (pTag === 'SCRIPT' || pTag === 'STYLE') continue;
        if (node.parentElement?.closest('.help-callout')) continue;

        if (node._origZhText === undefined) {
            const normInit = node.nodeValue.trim().replace(/\s+/g, ' ');
            if (STATIC_TEXT_EN[normInit]) {
                node._origZhText = node.nodeValue;
                node._normZhKey = normInit;
            } else {
                node._origZhText = null;
            }
        }

        if (node._origZhText) {
            if (isEn()) {
                const lead = (node._origZhText.match(/^\s*/) || [''])[0];
                const trail = (node._origZhText.match(/\s*$/) || [''])[0];
                const translated = lead + STATIC_TEXT_EN[node._normZhKey] + trail;
                if (node.nodeValue !== translated) node.nodeValue = translated;
            } else if (node.nodeValue !== node._origZhText) {
                node.nodeValue = node._origZhText;
            }
        }
    }
}

function applyAppearance() {
    document.documentElement.dataset.theme = adminDarkTheme ? 'dark' : 'light';
    const btn = document.getElementById('btn-admin-theme');
    if (btn) {
        btn.textContent = adminDarkTheme ? t('浅色外观', 'Light Mode') : t('深色外观', 'Dark Mode');
    }
}

function toggleAdminTheme() {
    adminDarkTheme = !adminDarkTheme;
    localStorage.setItem('arb_desk_dark', String(adminDarkTheme));
    applyAppearance();
}

// v4.0 Enterprise Auth & Separated Services Static Translation Patch
Object.assign(STATIC_TEXT_EN, {
    '独立系统管理与调度后台': 'Standalone Admin & Fleet Console',
    '独立只读实时观测终端': 'Standalone Read-Only Observation Desk',
    '登录企业管理后台': 'Sign In to Admin Console',
    '登录实时观测台': 'Sign In to Observation Desk',
    '管理员 / 交易员登录账号': 'Operator Username',
    '观测员 / 审计员登录账号': 'Observer Username',
    '登录密码': 'Password',
    '修改密码': 'Change Password',
    '退出登录': 'Sign Out',
    '+ 新增系统账号': '+ New Operator Account',
    '刷新会话': 'Refresh Sessions',
    '系统账号管理（SQLite 持久化 · PBKDF2-HMAC-SHA256 盐值加密）': 'Operator Directory (SQLite Persisted · PBKDF2-HMAC-SHA256)',
    '当前在线登录会话监控（支持一键强制踢下线）': 'Active Login Sessions (Real-Time Revocation)',
    '允许访问的服务端': 'Permitted Services',
    '最近登录时间': 'Last Login',
    '会话 ID': 'Session ID',
    '登录门户': 'Portal',
    '登录时间': 'Signed In At',
    '过期时间': 'Expires At',
    '只读观测隔离实例': 'Isolated Read-Only Instance',
    'ⓘ 6大策略原理说明': 'ⓘ 6-Strategy Encyclopedia',
    '导出 Excel / CSV 对账单': 'Export Excel / CSV Blotter',
    '集群运行实况与模拟盘演练台（无需切出管理后台即可执行演练与日常运维）': 'Live Cluster Health & Paper-Mode Operations Drill Bar'
});


function setInlineSegActive(containerId, val) {
    document.querySelectorAll(`#${containerId} .inline-seg-btn`).forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-val') === val);
    });
}

function setOppFilter(val) {
    oppFilterType = val;
    setInlineSegActive('seg-opp-filter', val);
    if (latestState) renderOpportunities(latestState.recent_opportunities || [], latestState.stats?.opportunities_detected || 0);
}

function setBookFilter(val) {
    bookFilterType = val;
    setInlineSegActive('seg-book-filter', val);
    if (latestState) renderBooksAndFunding(latestState.books || [], latestState.funding || []);
}

function setExecFilter(val) {
    execFilterType = val;
    setInlineSegActive('seg-exec-filter', val);
    if (latestState) renderOmsAndTriangles(latestState.dust || [], latestState.discovered_triangles || [], latestState.recent_executions || []);
}

function setAttrDim(val) {
    attrDimFilter = val;
    setInlineSegActive('seg-attr-dim', val);
    if (latestState) renderWaterfallAndDecay(latestState.waterfall || {}, latestState.alpha_decay || {});
}

function updateDeskHeader(viewId) {
    const meta = (isEn() ? DESK_PAGE_META_EN : DESK_PAGE_META)[viewId] || DESK_PAGE_META[viewId];
    if (!meta) return;
    setText('adm-breadcrumb-path', meta.path);
    setText('adm-page-title', meta.title);
    setText('adm-page-desc', meta.desc);
}

function switchView(viewId) {
    currentView = viewId;
    document.querySelectorAll('.view-pane').forEach(p => p.classList.remove('active'));
    const target = document.getElementById(`view-${viewId}`);
    if (target) target.classList.add('active');

    document.querySelectorAll('.side-btn').forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-view') === viewId);
    });

    updateDeskHeader(viewId);
    ensureLatestStateParsed();
    if (latestState) {
        renderActiveView(latestState);
    }
}

function updateWsBadgeText() {
    const badge = document.getElementById('badge-ws');
    if (!badge) return;
    if (wsConnected) {
        badge.className = 'tag tag-positive';
        badge.innerHTML = `<span class="dot"></span>${t('实时连接正常', 'WS Connected')}`;
    } else {
        badge.className = 'tag tag-warning';
        badge.innerHTML = `<span class="dot warn"></span>${t('正在重连...', 'Reconnecting...')}`;
    }
}

function toggleLanguage() {
    currentLang = currentLang === 'zh' ? 'en' : 'zh';
    localStorage.setItem('arb_lang', currentLang);
    applyLanguage();
    ensureLatestStateParsed();
    if (latestState) renderDashboard(latestState);
}

function applyLanguage() {
    const dict = I18N[currentLang] || I18N.zh;
    document.querySelectorAll('[data-i18n]').forEach(el => {
        const k = el.getAttribute('data-i18n');
        if (dict[k]) el.textContent = dict[k];
    });
    applyStaticDomTranslation();
    applyAppearance();
    updateDeskHeader(currentView);
    updateDeskUserPill();
    updateWsBadgeText();
    const guideModal = document.getElementById('modal-strategy-guide');
    if (guideModal && guideModal.classList.contains('open')) {
        updateGuideModalHeaderTitle();
        renderModalStrategyGuide(activeGuideArch);
    }
}

function fmtTime(ms) {
    if (!ms) return '--';
    return new Date(ms).toLocaleTimeString();
}

function fmtNum(v, dp = 2) {
    const n = Number(v || 0);
    return n.toLocaleString(undefined, { minimumFractionDigits: dp, maximumFractionDigits: dp });
}

function bpsToPctText(bps) {
    const b = Number(bps || 0);
    return `${b} bps (${(b / 100).toFixed(3)}%)`;
}

// Lightweight DOM diff helpers — skip mutations & layout reflows when content is identical
function setText(idOrEl, val) {
    const el = typeof idOrEl === 'string' ? document.getElementById(idOrEl) : idOrEl;
    if (!el) return;
    const next = String(val ?? '');
    if (el.textContent !== next) {
        el.textContent = next;
    }
}

function setClass(idOrEl, cls) {
    const el = typeof idOrEl === 'string' ? document.getElementById(idOrEl) : idOrEl;
    if (el && el.className !== cls) {
        el.className = cls;
    }
}

function setHtml(idOrEl, html) {
    const el = typeof idOrEl === 'string' ? document.getElementById(idOrEl) : idOrEl;
    if (!el) return;
    if (el._prevHtml !== html) {
        el._prevHtml = html;
        el.innerHTML = html;
    }
}

function openModal(id) {
    const el = document.getElementById(id);
    if (el) el.classList.add('open');
}

function closeModal(id) {
    const el = document.getElementById(id);
    if (el) el.classList.remove('open');
}

function renderAdlLights(count) {
    let html = '<span class="adl-dots">';
    for (let i = 1; i <= 5; i++) {
        let cls = 'adl-dot';
        if (i <= count) {
            cls += count >= 4 ? ' lit-crit' : (count === 3 ? ' lit-warn' : ' lit-ok');
        }
        html += `<span class="${cls}"></span>`;
    }
    return html + '</span>';
}

function renderGlobalChrome(s) {
    if (!s || !s.stats) return;
    const st = s.stats;
    const rk = s.risk || {};
    const sub = s.subscriptions || { bandwidth_saved_pct: 0, active_topics_count: 0 };

    updateApiOriginBadge();
    setText('side-cfg-ver', `v${st.config_version}`);
    setText('side-ws-saved', `${sub.bandwidth_saved_pct}% (${sub.active_topics_count}${t('流', ' streams')})`);
    setText('side-uptime', `${st.uptime_secs}s`);

    setText('badge-exec-mode', st.execution_mode === 'live'
        ? t('模式: 实盘交易', 'Mode: Live Exec')
        : t('模式: 安全模拟盘', 'Mode: Paper Safe'));
    setText('badge-feed-mode', st.feed_mode === 'live'
        ? t('行情: 纯实盘WS', 'Feed: Live WS')
        : t('行情: 实盘优先自动混合', 'Feed: Hybrid Live WS'));

    setText('badge-opps', st.opportunities_detected);
    setText('badge-topics', sub.active_topics_count);
    setText('badge-positions', st.open_positions_count);
    setText('badge-execs', (s.recent_executions || []).length);
    if (s.cluster) {
        setText('badge-shards', s.cluster.worker_shards_count);
    }
    if (s.fleet) {
        setText('badge-workers', s.fleet.online_workers_count);
    }

    setText('badge-alerts', st.unacknowledged_alerts_count);
    setClass('badge-alerts', st.unacknowledged_alerts_count > 0 ? 'nav-count alert' : 'nav-count');

    setHtml('gateway-pills', (s.venue_health || []).map(v => {
        const isolated = (rk.isolated_venues || []).includes(v.exchange);
        const cls = isolated ? 'tag-negative' : (v.status === 'LIVE_WS' ? 'tag-positive' : 'tag-warning');
        const label = isolated
            ? t('已临时隔离', 'Isolated')
            : (v.status === 'LIVE_WS' ? t('实盘行情正常', 'Live WS') : t('模拟行情运行', 'Sim Feed'));
        return `<span class="tag ${cls}">${v.exchange.toUpperCase()}: ${label}</span>`;
    }).join(''));

    if (rk.usdc_usdt_peg) {
        setText('peg-strip', `USDC: ${rk.usdc_usdt_peg} · FDUSD: ${rk.fdusd_usdt_peg} (${rk.stablecoin_peg_healthy ? t('锚定正常', 'Peg Healthy') : t('脱锚警报!', 'DEPEG ALERT!')})`);
        setClass('peg-strip', rk.stablecoin_peg_healthy ? 'tag tag-positive' : 'tag tag-negative');
    }

    const cb = document.getElementById('cb-banner');
    if (cb) {
        if (rk.circuit_breaker_active) {
            cb.classList.add('visible');
            setText('cb-reason', `${t('紧急风控停机中（只读观测提示）：', 'Circuit Breaker Active (Read-Only Notice): ')}${rk.circuit_breaker_reason || t('管理员已触发停机', 'Tripped by Administrator')}`);
        } else {
            cb.classList.remove('visible');
        }
    }
}

function renderOverviewKpis(s) {
    const st = s.stats;
    const rk = s.risk;
    const tr = s.treasury;

    setText('kpi-nav', `$${fmtNum(tr.total_protected_nav_usd, 2)}`);
    setText('kpi-inflight', t(
        `账户余额: $${fmtNum(tr.wallet_equity_usd, 0)} · 提币在途: $${fmtNum(tr.in_flight_usd, 0)}`,
        `Wallet Equity: $${fmtNum(tr.wallet_equity_usd, 0)} · In-Flight: $${fmtNum(tr.in_flight_usd, 0)}`
    ));

    const pnlVal = Number(st.cumulative_pnl_usd);
    setText('kpi-pnl', `${pnlVal >= 0 ? '+' : ''}$${fmtNum(pnlVal, 4)}`);
    setClass('kpi-pnl', `kpi-value ${pnlVal >= 0 ? 'pos' : 'neg'}`);
    setText('kpi-fees', t(
        `累计交易手续费: $${fmtNum(st.cumulative_fees_usd, 4)}`,
        `Cumulative Exchange Fees: $${fmtNum(st.cumulative_fees_usd, 4)}`
    ));

    setText('kpi-winrate', `${st.win_rate_pct}%`);
    setText('kpi-pf', t(
        `盈亏比: ${st.profit_factor} · 理论利润捕获率: ${st.edge_capture_ratio_pct}%`,
        `Profit Factor: ${st.profit_factor} · Edge Capture: ${st.edge_capture_ratio_pct}%`
    ));

    const survPct = Math.max(0, Math.min(100, Number(s.alpha_decay.survival_rate_50ms_pct || 0)));
    setText('kpi-decay', `${s.alpha_decay.survival_rate_50ms_pct}%`);
    setText('kpi-decay-sub', t(
        `50毫秒后平均滑落: ${s.alpha_decay.avg_decay_50ms_bps} bps`,
        `Avg 50ms Spread Decay: ${s.alpha_decay.avg_decay_50ms_bps} bps`
    ));
    const barSurv = document.getElementById('bar-survival');
    if (barSurv) {
        const w = `${survPct}%`;
        if (barSurv.style.width !== w) barSurv.style.width = w;
        setClass(barSurv, `progress-fill ${survPct >= 75 ? 'green' : (survPct >= 45 ? 'amber' : 'red')}`);
    }

    setText('kpi-fills', `${st.trades_filled} / ${st.trades_rolled_back}`);
    setText('kpi-lat', t(
        `平均双边执行耗时: ${st.avg_latency_us} 微秒`,
        `Avg Dual-Leg Execution: ${st.avg_latency_us} µs`
    ));

    const ddVal = Number(st.max_drawdown_usd || 0);
    const ddCap = Math.max(1, Number(rk.master_ceiling.ceiling_max_daily_drawdown_usd || 500));
    const ddPct = Math.min(100, Math.max(2, (ddVal / ddCap) * 100));
    setText('kpi-dd', `$${fmtNum(ddVal, 2)}`);
    setText('kpi-dd-cap', t(
        `每日最高亏损停机红线: $${fmtNum(ddCap, 0)}`,
        `Daily Drawdown Kill-Switch Cap: $${fmtNum(ddCap, 0)}`
    ));
    const barDd = document.getElementById('bar-drawdown');
    if (barDd) {
        const w = `${ddPct.toFixed(1)}%`;
        if (barDd.style.width !== w) barDd.style.width = w;
        setClass(barDd, `progress-fill ${ddPct < 50 ? 'green' : (ddPct < 80 ? 'amber' : 'red')}`);
    }
    setText('tag-dd-safe', ddPct < 50
        ? t('水位安全', 'Buffer Safe')
        : (ddPct < 80 ? t('接近警戒', 'Warning') : t('濒临停机', 'Near Limit')));
    setClass('tag-dd-safe', `tag ${ddPct < 50 ? 'tag-positive' : (ddPct < 80 ? 'tag-warning' : 'tag-negative')}`);
}

function renderActiveView(s) {
    if (!s || !s.stats) return;
    const st = s.stats;
    switch (currentView) {
        case 'desk-overview':
            renderOverviewKpis(s);
            renderPnlSvg(s.pnl_curve || []);
            renderDeskInstances(s.instances || []);
            renderOpportunitiesPreview(s.recent_opportunities || [], st.opportunities_detected || 0);
            break;
        case 'desk-opportunities':
            renderOpportunities(s.recent_opportunities || [], st.opportunities_detected || 0);
            break;
        case 'desk-market':
            renderBooksAndFunding(s.books || [], s.funding || []);
            break;
        case 'desk-ws':
            if (s.subscriptions) renderWsShards(s.subscriptions);
            break;
        case 'desk-derivatives':
            renderPositions(s.positions || []);
            break;
        case 'desk-oms':
            renderOmsAndTriangles(s.dust || [], s.discovered_triangles || [], s.recent_executions || []);
            break;
        case 'desk-waterfall':
            if (s.waterfall) renderWaterfallAndDecay(s.waterfall, s.alpha_decay || {});
            break;
        case 'desk-shields':
            if (s.risk) renderShieldsAndAlerts(s.risk, s.alerts || []);
            break;
        case 'desk-fleet':
            if (s.fleet) renderDeskFleetView(s.fleet);
            break;
        case 'desk-cluster':
            if (s.cluster) renderDeskClusterView(s.cluster);
            break;
        default:
            break;
    }
}

function renderDashboard(s) {
    if (!s || !s.stats) return;
    latestState = s;
    renderGlobalChrome(s);
    renderActiveView(s);
}

function renderPnlSvg(curve) {
    if (!curve || curve.length === 0) return;
    setText('chart-meta', t(`${curve.length} 个采样点`, `${curve.length} Samples`));
    const vals = curve.map(p => Number(p.cumulative_pnl_usd));
    const minV = Math.min(0, ...vals);
    const maxV = Math.max(0.05, ...vals);
    setText('chart-range-meta', t(
        `区间: $${fmtNum(minV, 2)} ~ +$${fmtNum(maxV, 2)}`,
        `Range: $${fmtNum(minV, 2)} ~ +$${fmtNum(maxV, 2)}`
    ));
    const span = (maxV - minV) || 1;
    const W = 640, H = 165;
    const pts = vals.map((v, idx) => {
        const x = curve.length === 1 ? W : (idx / (curve.length - 1)) * W;
        const y = H - ((v - minV) / span) * (H - 22) - 10;
        return `${x.toFixed(1)},${y.toFixed(1)}`;
    });
    const dLine = `M ${pts.join(' L ')}`;
    const lineEl = document.getElementById('pnl-line');
    if (lineEl && lineEl._prevD !== dLine) {
        lineEl._prevD = dLine;
        lineEl.setAttribute('d', dLine);
        const areaEl = document.getElementById('pnl-area');
        if (areaEl) areaEl.setAttribute('d', `M 0,${H} L ${pts.join(' L ')} L ${W},${H} Z`);
    }
}

function renderDeskInstances(instances) {
    setHtml('desk-instances-tbody', instances.map(i => {
        const stCls = i.stage === 'production_live' ? 'tag-positive' : (i.stage === 'shadow_paper' ? 'tag-cyan' : 'tag-warning');
        const pnl = Number(i.realized_pnl_usd);
        const safeName = localizeName(i.name).replace(/'/g, '');
        return `<tr>
            <td>
                <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;">
                    <strong>${localizeName(i.name)}</strong>
                    <button class="tip-pill-btn" onclick="openStrategyGuideModal('${i.archetype}', '${safeName}')">${t('ⓘ 原理', 'ⓘ Guide')}</button>
                </div>
                <div class="muted">${depthLabel(i.depth_tier)} · ${i.symbols.join(', ')}</div>
            </td>
            <td><span class="tag ${stCls}">${stageLabel(i.stage)}</span></td>
            <td class="num">${i.trades_count} / ${i.shadow_signals_count}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}"><strong>${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</strong></td>
        </tr>`;
    }).join(''));
}

function renderOpportunitiesPreview(opps, total) {
    setText('opps-overview-meta', t(
        `累计捕捉 ${total} 次净赚钱信号（已扣双边手续费与深度滑点）`,
        `${total} net-positive signals captured (after dual-leg fees & L2 VWAP slippage)`
    ));
    setHtml('opps-preview-tbody', opps.length ? opps.slice(0, 6).map(o => `<tr>
        <td class="mono muted">${fmtTime(o.detected_at_ms)}</td>
        <td><span class="tag ${strategyTagClass(o.strategy)}">${localizeStrategyLabel(o.strategy)}</span></td>
        <td class="mono">${localizeTradeSummary(o.summary)}</td>
        <td class="num">${bpsToPctText(o.gross_edge_bps)}</td>
        <td class="num pos"><strong>+${bpsToPctText(o.net_edge_bps)}</strong></td>
        <td class="num">$${fmtNum(o.notional_usd, 2)}</td>
        <td class="num pos"><strong>+$${fmtNum(o.expected_profit_usd, 4)}</strong></td>
    </tr>`).join('') : `<tr><td colspan="7" class="muted">${t('正在实时扫描各交易所盘口差价与永续合约资金费率...', 'Scanning real-time multi-exchange orderbooks and perpetual funding rates...')}</td></tr>`);
}

function renderOpportunities(opps, total) {
    setText('opps-meta', t(`累计捕捉 ${total} 次净赚钱机会`, `${total} Profitable Signals Captured`));
    const tb = document.getElementById('opps-tbody');
    if (!tb) return;
    const q = (document.getElementById('filter-opp-sym')?.value || '').trim().toUpperCase();
    const filtered = opps.filter(o => {
        const sKey = String(o.strategy || '').toLowerCase();
        const typeOk = oppFilterType === 'all' || sKey.includes(oppFilterType);
        const symOk = !q || String(o.summary || '').toUpperCase().includes(q) || String(o.route_key || '').toUpperCase().includes(q);
        return typeOk && symOk;
    });

    if (!filtered.length) {
        setHtml(tb, `<tr><td colspan="8" class="muted">${t('当前筛选条件下暂无套利信号，可切换上方策略标签或清空币种搜索词。', 'No arbitrage signals match the current filter. Try switching strategy tabs or clearing the search filter.')}</td></tr>`);
        return;
    }
    setHtml(tb, filtered.slice(0, 30).map(o => `<tr>
        <td class="mono muted">${fmtTime(o.detected_at_ms)}</td>
        <td><span class="tag ${strategyTagClass(o.strategy)}">${localizeStrategyLabel(o.strategy)}</span></td>
        <td class="mono">${localizeTradeSummary(o.summary)}</td>
        <td class="num">${bpsToPctText(o.gross_edge_bps)}</td>
        <td class="num muted">${o.estimated_fees_bps} bps</td>
        <td class="num pos"><strong>+${bpsToPctText(o.net_edge_bps)}</strong></td>
        <td class="num">$${fmtNum(o.notional_usd, 2)}</td>
        <td class="num pos"><strong>+$${fmtNum(o.expected_profit_usd, 4)}</strong></td>
    </tr>`).join(''));
}

function renderWsShards(sub) {
    setText('ws-kpi-active', t(`${sub.active_topics_count} 个频道`, `${sub.active_topics_count} Topics`));
    setText('ws-kpi-pruned', t(`${sub.pruned_idle_topics_count} 个频道`, `${sub.pruned_idle_topics_count} Topics`));
    setText('ws-kpi-saved', `${sub.bandwidth_saved_pct}%`);
    const barSav = document.getElementById('bar-ws-saved');
    if (barSav) {
        const w = `${Math.min(100, Number(sub.bandwidth_saved_pct || 0))}%`;
        if (barSav.style.width !== w) barSav.style.width = w;
    }
    setText('ws-gov-meta', t(
        `共运行 ${sub.shards.length} 个 WebSocket 连接分片 · 自动限制单连接流数防断线`,
        `Running ${sub.shards.length} active WS shards · Auto-caps streams per socket`
    ));

    setHtml('ws-shards-tbody', sub.shards.map(sh => {
        const pct = Math.min(100, Math.round((sh.stream_count / Math.max(1, sh.max_capacity)) * 100));
        return `<tr>
            <td class="mono cyan-text"><strong>${sh.shard_id}</strong></td>
            <td><span class="tag">${sh.exchange.toUpperCase()}</span></td>
            <td style="min-width:130px;">
                <div class="progress-track"><div class="progress-fill ${pct > 80 ? 'amber' : 'green'}" style="width:${pct}%;"></div></div>
            </td>
            <td class="num">${sh.stream_count} / ${sh.max_capacity} (${pct}%)</td>
            <td class="num">${sh.estimated_kbps} kbps</td>
            <td class="mono muted">${sh.topics.slice(0, 3).join(', ')}${sh.topics.length > 3 ? ' ...' : ''}</td>
        </tr>`;
    }).join(''));
}

function renderBooksAndFunding(books, funding) {
    const sortedFunding = [...funding].sort((a, b) => Number(b.funding_rate) - Number(a.funding_rate));
    setHtml('funding-tbody', sortedFunding.map(f => {
        const bps = (Number(f.funding_rate) * 10000).toFixed(2);
        const apr = (Number(f.funding_rate) * 3 * 365 * 100).toFixed(1);
        return `<tr>
            <td class="mono"><strong>${f.symbol}</strong></td>
            <td><span class="tag">${f.exchange.toUpperCase()}</span></td>
            <td class="num ${bps >= 0 ? 'pos' : 'neg'}">${bps >= 0 ? '+' : ''}${bps} bps</td>
            <td class="num ${apr >= 25 ? 'pos' : ''}"><strong>${apr}%</strong> ${apr >= 25 ? `<span class="tag tag-positive">${t('高息推荐', 'High Yield')}</span>` : ''}</td>
            <td class="num">$${fmtNum(f.mark_price, 2)}</td>
            <td><span class="tag ${f.source === 'live_ws' ? 'tag-positive' : ''}">${f.source === 'live_ws' ? t('实盘WS', 'Live WS') : t('模拟行情', 'Sim Feed')}</span></td>
        </tr>`;
    }).join(''));

    const q = (document.getElementById('filter-book-sym')?.value || '').trim().toUpperCase();
    const filteredBooks = books.filter(b => {
        const instOk = bookFilterType === 'all' || b.instrument === bookFilterType;
        const symOk = !q || b.symbol.toUpperCase().includes(q) || b.exchange.toUpperCase().includes(q);
        return instOk && symOk;
    });

    setHtml('books-tbody', filteredBooks.slice(0, 32).map(b => {
        const bid = b.bids[0]?.price || 0;
        const ask = b.asks[0]?.price || 0;
        const spreadBps = bid > 0 ? (((ask - bid) / bid) * 10000).toFixed(2) : '0.00';
        const bidDepth = b.bids.reduce((acc, l) => acc + Number(l.price) * Number(l.quantity), 0);
        const askDepth = b.asks.reduce((acc, l) => acc + Number(l.price) * Number(l.quantity), 0);
        return `<tr>
            <td class="mono"><strong>${b.symbol}</strong></td>
            <td><span class="tag ${b.instrument === 'spot' ? 'tag-cyan' : ''}">${b.instrument === 'spot' ? t('现货', 'Spot') : t('永续合约', 'Perp')}</span></td>
            <td><strong>${b.exchange.toUpperCase()}</strong></td>
            <td class="num pos">${bid}</td>
            <td class="num neg">${ask}</td>
            <td class="num">${spreadBps} bps</td>
            <td class="num muted">$${fmtNum(bidDepth, 0)}</td>
            <td class="num muted">$${fmtNum(askDepth, 0)}</td>
            <td><span class="tag ${b.source === 'live_ws' ? 'tag-positive' : ''}">${b.source === 'live_ws' ? t('实盘WS', 'Live WS') : t('模拟行情', 'Sim Feed')}</span></td>
        </tr>`;
    }).join('') || `<tr><td colspan="9" class="muted">${t('没有匹配的盘口数据', 'No matching orderbooks found')}</td></tr>`);
}

function renderPositions(positions) {
    if (!positions.length) {
        setHtml('positions-tbody', `<tr><td colspan="10" class="muted">${t('当前暂无持仓中的期现对冲收息仓位。', 'No open delta-neutral cash & carry positions at this moment.')}</td></tr>`);
        return;
    }
    setHtml('positions-tbody', positions.map(p => {
        const dist = Number(p.distance_to_liq_pct);
        const distCls = dist < 18 ? 'neg' : (dist < 25 ? 'warn-text' : 'pos');
        const barCls = dist < 18 ? 'red' : (dist < 25 ? 'amber' : 'green');
        const pnl = Number(p.net_pnl_usd);
        return `<tr>
            <td class="mono"><strong>${p.exchange.toUpperCase()} · ${p.symbol}</strong><div class="muted">${t(`每 ${p.funding_interval_hours} 小时结算收息`, `Settles every ${p.funding_interval_hours}h`)}</div></td>
            <td><span class="tag ${p.status === 'open' ? 'tag-positive' : ''}">${p.status === 'open' ? t('持仓收息中', 'Accruing Yield') : t('已平仓', 'Closed')}</span></td>
            <td class="num">${p.base_qty} ($${fmtNum(p.notional_usd, 0)})</td>
            <td class="num">${p.leverage}x / ${p.margin_ratio_pct}%</td>
            <td style="min-width:125px;">
                <div class="mono ${distCls}"><strong>${p.distance_to_liq_pct}%</strong></div>
                <div class="progress-track"><div class="progress-fill ${barCls}" style="width:${Math.min(100, dist * 2)}%;"></div></div>
            </td>
            <td>${renderAdlLights(p.adl_lights || 2)}</td>
            <td class="num">${p.breakeven_days} ${t('天', 'd')}</td>
            <td class="num pos"><strong>${p.current_apr_pct}%</strong></td>
            <td class="num pos">+$${fmtNum(p.accrued_funding_usd, 4)}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}"><strong>${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</strong></td>
            
        </tr>`;
    }).join(''));
}

function renderOmsAndTriangles(dust, triangles, execs) {
    setHtml('dust-tbody', dust.length ? dust.map(d => `<tr>
        <td><strong>${d.exchange.toUpperCase()}</strong></td>
        <td class="mono">${d.asset}</td>
        <td class="num">${d.dust_qty}</td>
        <td class="num">$${d.estimated_usd}</td>
        <td><span class="tag ${d.sweepable ? 'tag-positive' : ''}">${d.sweepable ? t('满$5可换回USDT', 'Ready to Sweep (>= $5)') : t('未满$5累计中', 'Accumulating (< $5)')}</span></td>
    </tr>`).join('') : `<tr><td colspan="5" class="muted">${t('账户干净，当前没有零散碎币残余', 'Clean ledger — zero fractional coin dust pending')}</td></tr>`);

    setHtml('triangles-tbody', triangles.map(tr => `<tr>
        <td class="mono cyan-text"><strong>${tr.name}</strong></td>
        <td><span class="tag">${tr.quote_asset}</span></td>
        <td class="mono">${tr.leg1_symbol}</td>
        <td class="mono">${tr.leg2_symbol}</td>
        <td class="mono">${tr.leg3_symbol}</td>
    </tr>`).join(''));

    const filteredExecs = execs.filter(e => execFilterType === 'all' || e.status === execFilterType);
    setHtml('execs-tbody', filteredExecs.length ? filteredExecs.slice(0, 30).map(e => {
        const pnl = Number(e.realized_pnl_usd);
        const stCls = e.status === 'filled' ? 'tag-positive' : 'tag-warning';
        const stText = e.status === 'filled' ? t('双边成功', 'Dual-Leg Filled') : t('单边失败已自动平仓', 'Auto-Unwound');
        return `<tr>
            <td class="mono muted">${fmtTime(e.timestamp_ms)}</td>
            <td><span class="tag ${strategyTagClass(e.strategy)}">${localizeStrategyLabel(e.strategy)}</span></td>
            <td><span class="tag ${stCls}">${stText}</span></td>
            <td class="mono">${localizeTradeSummary(e.summary)}</td>
            <td class="num">$${fmtNum(e.notional_usd, 2)}</td>
            <td class="num muted">$${fmtNum(e.total_fees_usd, 4)}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}"><strong>${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</strong></td>
            <td class="num muted">${e.total_latency_us} ${t('微秒', 'µs')}</td>
        </tr>`;
    }).join('') : `<tr><td colspan="8" class="muted">${t('当前筛选状态下暂无成交记录', 'No execution records match the selected status')}</td></tr>`);
}

function renderWaterfallAndDecay(wf, decay) {
    const netVal = Number(wf.net_realized_pnl_usd || 0);
    setText('wf-net-banner', `${t('最终落袋净利润: ', 'Net Realized Profit: ')}${netVal >= 0 ? '+' : ''}$${fmtNum(netVal, 4)}`);
    setClass('wf-net-banner', `tag ${netVal >= 0 ? 'tag-positive' : 'tag-negative'}`);

    const incomes = [
        { label: t('➕ 跨所搬砖与三角毛差价收入', '➕ Gross Spatial & Triangular Spread'), val: Number(wf.gross_spread_usd || 0) },
        { label: t('➕ 永续合约资金费利息收入', '➕ Perpetual Funding Rate Yield'), val: Number(wf.funding_income_usd || 0) },
        { label: t('➕ 挂单做市负费率返佣收入', '➕ Passive Maker Fee Rebates'), val: Number(wf.maker_rebates_usd || 0) },
        { label: t('➕ 期现基差回归贡献', '➕ Spot-Perp Basis Convergence'), val: Number(wf.basis_convergence_usd || 0) }
    ];
    const costs = [
        { label: t('➖ 交易所吃单手续费支出', '➖ Exchange Taker Fees'), val: Math.abs(Number(wf.taker_fees_usd || 0)) },
        { label: t('➖ 盘口深度滑点损耗', '➖ Orderbook VWAP Slippage'), val: Math.abs(Number(wf.slippage_cost_usd || 0)) },
        { label: t('➖ 单边失败应急平仓磨损', '➖ Single-Leg Rollback Friction'), val: Math.abs(Number(wf.rollback_friction_usd || 0)) }
    ];
    const maxScale = Math.max(0.01, ...incomes.map(i => Math.abs(i.val)), ...costs.map(c => c.val));

    setHtml('wf-income-col', incomes.map(it => {
        const pct = Math.min(100, Math.round((Math.abs(it.val) / maxScale) * 100));
        return `<div class="wf-bar-row">
            <div class="wf-bar-top">
                <span class="kpi-label">${it.label}</span>
                <strong class="mono pos">+${fmtNum(it.val, 4)} USD</strong>
            </div>
            <div class="progress-track"><div class="progress-fill green" style="width:${pct}%;"></div></div>
        </div>`;
    }).join(''));

    setHtml('wf-cost-col', costs.map(it => {
        const pct = Math.min(100, Math.round((it.val / maxScale) * 100));
        return `<div class="wf-bar-row">
            <div class="wf-bar-top">
                <span class="kpi-label">${it.label}</span>
                <strong class="mono neg">-${fmtNum(it.val, 4)} USD</strong>
            </div>
            <div class="progress-track"><div class="progress-fill red" style="width:${pct}%;"></div></div>
        </div>`;
    }).join('') + `<div class="wf-bar-row" style="border-color:var(--apple-blue);">
        <div class="wf-bar-top">
            <span class="kpi-label"><strong>${t('〓 扣除全部成本后最终落袋净赚', '〓 Final Net Realized Profit (After All Costs)')}</strong></span>
            <strong class="mono ${netVal >= 0 ? 'pos' : 'neg'}" style="font-size:16px;">${netVal >= 0 ? '+' : ''}$${fmtNum(netVal, 4)}</strong>
        </div>
    </div>`);

    const rows = [];
    Object.entries(wf.by_strategy || {}).forEach(([k, v]) => rows.push(['按套利策略', t('按套利策略', 'By Strategy'), localizeStrategyLabel(k), v]));
    Object.entries(wf.by_symbol || {}).forEach(([k, v]) => rows.push(['按交易币对', t('按交易币对', 'By Pair'), k, v]));
    Object.entries(wf.by_exchange || {}).forEach(([k, v]) => rows.push(['按交易所', t('按交易所', 'By Exchange'), k.toUpperCase(), v]));
    const filteredRows = rows.filter(r => attrDimFilter === 'all' || r[0] === attrDimFilter);

    setHtml('attribution-tbody', filteredRows.length ? filteredRows.map(([, dimLabel, name, v]) => {
        const n = Number(v);
        return `<tr><td><span class="tag">${dimLabel}</span></td><td class="mono"><strong>${name}</strong></td><td class="num ${n >= 0 ? 'pos' : 'neg'}"><strong>${n >= 0 ? '+' : ''}$${fmtNum(n, 4)}</strong></td></tr>`;
    }).join('') : `<tr><td colspan="3" class="muted">${t('等待成交后自动生成多维收益贡献榜...', 'Waiting for executed trades to populate attribution table...')}</td></tr>`);

    setHtml('decay-tbody', (decay.recent_samples || []).map(s => `<tr>
        <td class="mono"><strong>${s.route_key}</strong></td>
        <td class="num pos">+${s.initial_net_edge_bps} bps</td>
        <td class="num">${s.edge_after_50ms_bps} bps</td>
        <td class="num muted">${s.edge_after_150ms_bps} bps</td>
        <td><span class="tag ${s.survived_50ms ? 'tag-positive' : 'tag-negative'}">${s.survived_50ms ? t('来得及吃单', 'Executable @ 50ms') : t('差价已消失', 'Decayed')}</span></td>
    </tr>`).join('') || `<tr><td colspan="5" class="muted">${t('触发信号后系统会自动实测 50 毫秒与 150 毫秒后的残余利润...', 'Benchmarks residual spread 50ms & 150ms after each detected signal...')}</td></tr>`);
}

function renderShieldsAndAlerts(rk, alerts) {
    const shields = [
        {
            title: t('1. 防暂停充提假差价保护', '1. Suspended-Wallet Fake-Spread Trap Shield'),
            status: t('实时保护中', 'Active Guard'),
            cls: 'tag-positive',
            desc: t(
                `当跨所差价异常超过 ${(rk.master_ceiling.max_rational_spread_bps / 100).toFixed(2)}% (${rk.master_ceiling.max_rational_spread_bps} bps) 或检测到充提维护时自动拒单，防低买后提不出币。`,
                `Automatically blocks spatial entry when cross-venue spread exceeds ${(rk.master_ceiling.max_rational_spread_bps / 100).toFixed(2)}% (${rk.master_ceiling.max_rational_spread_bps} bps) or wallet deposits/withdrawals are offline.`
            )
        },
        {
            title: t('2. 防稳定币暴跌脱锚保护', '2. Stablecoin Depeg Circuit Breaker'),
            status: rk.stablecoin_peg_healthy ? t('锚定正常', 'Peg Healthy') : t('已停机保护', 'Halted'),
            cls: rk.stablecoin_peg_healthy ? 'tag-positive' : 'tag-negative',
            desc: t(
                `实时监控 USDC (${rk.usdc_usdt_peg}) 与 FDUSD (${rk.fdusd_usdt_peg})，偏离 $1.00 超过 ${(rk.master_ceiling.max_stablecoin_depeg_bps / 100).toFixed(2)}% 立即熔断。`,
                `Monitors live USDC (${rk.usdc_usdt_peg}) & FDUSD (${rk.fdusd_usdt_peg}) BBO; trips global breaker if deviation from $1.00 exceeds ${(rk.master_ceiling.max_stablecoin_depeg_bps / 100).toFixed(2)}%.`
            )
        },
        {
            title: t('3. 单交易所故障独立隔离', '3. Per-Venue Fault Isolation Pod'),
            status: (rk.isolated_venues || []).length ? `${t('已隔离', 'Isolated')}: ${rk.isolated_venues.join(',')}` : t('三所全部健康', 'All 3 Venues Healthy'),
            cls: (rk.isolated_venues || []).length ? 'tag-warning' : 'tag-positive',
            desc: t(
                '某一家交易所接口卡顿或维护时，仅临时隔离该交易所，其余两家正常交易所继续运行套利。',
                'Quarantines a degraded exchange independently while allowing healthy venues to continue trading uninterrupted.'
            )
        }
    ];
    setHtml('shields-grid', shields.map(sh => `<div class="step-card">
        <div style="display:flex;justify-content:space-between;align-items:center;">
            <strong>${sh.title}</strong>
            <span class="tag ${sh.cls}">${sh.status}</span>
        </div>
        <span class="muted">${sh.desc}</span>
    </div>`).join(''));

    setHtml('risk-rejects-tbody', (rk.recent_rejections || []).slice(0, 15).map(r => `<tr>
        <td class="mono muted">${fmtTime(r.timestamp_ms)}</td>
        <td><span class="tag ${strategyTagClass(r.strategy)}">${localizeStrategyLabel(r.strategy)}</span></td>
        <td class="mono">${r.route_key}</td>
        <td class="neg">${r.reason}</td>
    </tr>`).join('') || `<tr><td colspan="4" class="muted">${t('当前运行平稳，没有被风控拦截的异常订单', 'System nominal — zero pre-trade risk rejections')}</td></tr>`);

    setHtml('alerts-tbody', (alerts || []).slice(0, 15).map(a => `<tr>
        <td class="mono muted">${fmtTime(a.timestamp_ms)}</td>
        <td><span class="tag ${a.severity === 'critical' ? 'tag-negative' : (a.severity === 'warning' ? 'tag-warning' : 'tag-cyan')}">${localizeSeverity(a.severity)}</span></td>
        <td><strong>${a.title}</strong></td>
        <td class="muted">${a.message}</td>
    </tr>`).join('') || `<tr><td colspan="4" class="muted">${t('暂无告警通知', 'No active alerts')}</td></tr>`);
}

function sandboxStatusBadge(status) {
    if (status === 'healthy') {
        return `<span class="tag tag-positive">${t('健康运行', 'HEALTHY')}</span>`;
    }
    if (status === 'quarantined_panic') {
        return `<span class="tag tag-negative">${t('已隔离 (捕获Panic)', 'QUARANTINED (PANIC)')}</span>`;
    }
    if (status === 'quarantined_latency_sla') {
        return `<span class="tag tag-warning">${t('已隔离 (耗时超限)', 'QUARANTINED (SLA)')}</span>`;
    }
    return `<span class="tag">${status}</span>`;
}

function renderDeskClusterView(cl) {
    if (!cl) return;
    const totalConflated = (cl.shards || []).reduce((acc, s) => acc + Number(s.conflated_ticks_total || 0), 0);

    setText('desk-cl-role', cl.active_node_role || 'all-in-one');
    setText('desk-cl-shards', t(`${cl.worker_shards_count} 个独立分片`, `${cl.worker_shards_count} Shards`));
    setText('desk-cl-syms', t(
        `O(1) 倒排索引路由币对: ${cl.indexed_symbols_count} · 策略绑定: ${cl.indexed_strategy_bindings}`,
        `O(1) Indexed Pairs: ${cl.indexed_symbols_count} · Strategy Bindings: ${cl.indexed_strategy_bindings}`
    ));
    setText('desk-cl-pruned', `${cl.inverted_index_pruned_pct}%`);
    setText('desk-cl-conflated', fmtNum(totalConflated, 0));
    setText('desk-cl-wal', t(
        `异步 WAL 已落盘批次: ${cl.wal_writer.flushed_batches_total} · 队列积压: ${cl.wal_writer.pending_queue_depth}`,
        `Async WAL Batches: ${cl.wal_writer.flushed_batches_total} · Pending Queue: ${cl.wal_writer.pending_queue_depth}`
    ));

    setHtml('desk-planes-grid', (cl.planes || []).map(p => `
        <div class="step-card">
            <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:6px;">
                <strong class="mono cyan-text">${p.plane_id} (${p.role})</strong>
                <span class="tag tag-positive">${p.status}</span>
            </div>
            <div style="font-size:13px;margin-bottom:4px;">${p.detail}</div>
            <div class="muted" style="font-size:12px;">${p.isolation_mode}</div>
        </div>
    `).join(''));

    setHtml('desk-shards-tbody', (cl.shards || []).map(sh => `
        <tr>
            <td class="mono cyan-text"><strong>shard-${sh.shard_id}</strong></td>
            <td class="num">${sh.assigned_symbols_count}</td>
            <td class="num">${sh.pending_dirty_symbols}</td>
            <td class="num">${fmtNum(sh.batches_drained_total, 0)}</td>
            <td class="num pos">${fmtNum(sh.conflated_ticks_total, 0)}</td>
            <td class="num mono">${sh.last_batch_eval_us} µs / ${sh.max_batch_eval_us} µs</td>
        </tr>
    `).join(''));

    setHtml('desk-sandboxes-tbody', (cl.sandboxes || []).map(sb => `
        <tr>
            <td><strong>${sb.label}</strong><div class="mono muted" style="font-size:11px;">${sb.strategy_id}</div></td>
            <td>${sandboxStatusBadge(sb.status)}</td>
            <td class="num">${fmtNum(sb.evaluations_total, 0)}</td>
            <td class="num ${sb.panics_caught_total > 0 ? 'neg' : 'muted'}"><strong>${sb.panics_caught_total}</strong></td>
            <td class="num mono">${sb.last_eval_us} µs / ${sb.max_eval_us} µs</td>
        </tr>
    `).join(''));
}

// ================= 120FPS SCROLL-SAFE WEBSOCKET SCHEDULER =================
// Pauses JSON parsing & DOM mutations during active scroll/wheel/touch gestures,
// and coalesces routine 250ms backend WS pushes onto requestAnimationFrame.
const WS_MIN_RENDER_INTERVAL_MS = 500;
let scrollIdleAtMs = 0;
let scrollResumeTimer = null;
let pendingWsRaw = null;
let wsRafId = 0;
let wsThrottleTimer = null;
let lastWsRenderMs = 0;

function ensureLatestStateParsed() {
    if (pendingWsRaw) {
        try {
            latestState = JSON.parse(pendingWsRaw);
        } catch (_) {}
        pendingWsRaw = null;
    }
    return latestState;
}

function flushPendingWsRender() {
    if (!pendingWsRaw) return;
    if (performance.now() < scrollIdleAtMs) return;
    if (wsRafId) return;

    wsRafId = requestAnimationFrame(() => {
        wsRafId = 0;
        if (!pendingWsRaw || performance.now() < scrollIdleAtMs) return;
        const parsed = ensureLatestStateParsed();
        if (parsed) {
            lastWsRenderMs = performance.now();
            renderDashboard(parsed);
        }
    });
}

function handleScrollActivity() {
    scrollIdleAtMs = performance.now() + 220;
    if (scrollResumeTimer) clearTimeout(scrollResumeTimer);
    scrollResumeTimer = setTimeout(() => {
        scrollResumeTimer = null;
        flushPendingWsRender();
    }, 230);
}

window.addEventListener('scroll', handleScrollActivity, { passive: true, capture: true });
window.addEventListener('wheel', handleScrollActivity, { passive: true });
window.addEventListener('touchmove', handleScrollActivity, { passive: true });

function scheduleWsRawUpdate(rawJson) {
    pendingWsRaw = rawJson;
    const now = performance.now();
    if (now < scrollIdleAtMs) {
        return;
    }
    const elapsed = now - lastWsRenderMs;
    if (elapsed >= WS_MIN_RENDER_INTERVAL_MS) {
        flushPendingWsRender();
    } else if (!wsThrottleTimer) {
        wsThrottleTimer = setTimeout(() => {
            wsThrottleTimer = null;
            flushPendingWsRender();
        }, WS_MIN_RENDER_INTERVAL_MS - elapsed);
    }
}

function workerStatusBadge(status) {
    if (status === 'online') {
        return `<span class="tag tag-positive">${t('在线运行', 'ONLINE')}</span>`;
    }
    if (status === 'draining') {
        return `<span class="tag tag-warning">${t('优雅排空中', 'DRAINING')}</span>`;
    }
    if (status === 'drained') {
        return `<span class="tag tag-warning">${t('已安全排空', 'DRAINED')}</span>`;
    }
    return `<span class="tag tag-negative">${t('失联已隔离', 'OFFLINE (FENCED)')}</span>`;
}

function formatVenueRttBadges(probes) {
    if (!probes || probes.length === 0) return '<span class="muted">--</span>';
    const sorted = [...probes].sort((a, b) => a.rtt_ms - b.rtt_ms);
    const minRtt = sorted[0]?.rtt_ms ?? 9999;
    return probes.map(p => {
        const cls = p.rtt_ms === minRtt ? 'tag-positive' : 'tag';
        return `<span class="tag ${cls} mono" style="margin-right:4px;">${String(p.exchange).toUpperCase()} ${p.rtt_ms}ms</span>`;
    }).join('');
}

function renderFailoverRows(events) {
    if (!events || events.length === 0) {
        return `<tr><td colspan="5" class="muted">${t('集群运行平稳，暂无节点故障漂移或策略迁移记录', 'Fleet healthy — no failover or lease migration events recorded yet')}</td></tr>`;
    }
    return events.map(ev => `
        <tr>
            <td class="mono muted">${fmtTime(ev.timestamp_ms)}</td>
            <td><strong>${localizeName(ev.strategy_name)}</strong><div class="mono muted" style="font-size:11px;">${ev.instance_id}</div></td>
            <td class="mono"><span class="neg">${ev.from_node_id}</span> &rarr; <span class="pos"><strong>${ev.to_node_id}</strong></span></td>
            <td class="num mono cyan-text"><strong>epoch #${ev.new_lease_epoch}</strong></td>
            <td>${ev.trigger_reason}</td>
        </tr>
    `).join('');
}

function renderDeskFleetView(fl) {
    if (!fl) return;
    setText('desk-fl-online', t(`${fl.online_workers_count} 台在线`, `${fl.online_workers_count} Online`));
    setText('desk-fl-sub', t(
        `排空维护: ${fl.draining_workers_count} · 离线已隔离: ${fl.offline_workers_count}`,
        `Draining: ${fl.draining_workers_count} · Offline Fenced: ${fl.offline_workers_count}`
    ));
    setText('desk-fl-fo-badge', fl.auto_failover_enabled
        ? t('自动故障转移已开启', 'Auto-Failover Enabled')
        : t('自动故障转移已关闭', 'Auto-Failover Disabled'));
    setClass('desk-fl-fo-badge', `tag ${fl.auto_failover_enabled ? 'tag-cyan' : 'tag-warning'}`);
    setText('desk-fl-ttl', t(`${(fl.lease_ttl_ms / 1000).toFixed(1)}s 租约`, `${(fl.lease_ttl_ms / 1000).toFixed(1)}s Lease`));
    setText('desk-fl-exp', `$${fmtNum(fl.cluster_exposure_used_usd, 0)} / $${fmtNum(fl.cluster_exposure_limit_usd, 0)}`);
    setText('desk-fl-api', t(
        `观测端只读接口: ${formatHostShort(deskApiOrigin)}`,
        `Read-Only Desk-API: ${formatHostShort(deskApiOrigin)}`
    ));

    const leaseByInst = new Map((fl.assignments || []).map(a => [a.instance_id, a]));

    setHtml('desk-fleet-nodes-tbody', (fl.nodes || []).map(n => {
        const pnl = Number(n.realized_pnl_usd || 0);
        const stratTags = (n.assigned_instance_ids || []).map(id => {
            const l = leaseByInst.get(id);
            const label = l ? localizeName(l.strategy_name) : id;
            return `<span class="tag tag-cyan" style="margin:2px;">${label}</span>`;
        }).join('') || `<span class="muted">${t('空闲待命', 'Standby')}</span>`;

        return `<tr>
            <td>
                <strong class="mono cyan-text">${n.node_id}</strong>
                <div class="muted" style="font-size:11px;">${n.region} / ${n.zone} · ${n.listen_addr}</div>
            </td>
            <td>${workerStatusBadge(n.status)}</td>
            <td class="num mono">epoch #${n.lease_epoch}</td>
            <td>${formatVenueRttBadges(n.venue_latencies)}</td>
            <td class="num mono">${n.cpu_usage_pct}% / ${n.worker_shards} ${t('核', 'sh')}</td>
            <td class="num mono">$${fmtNum(n.risk_quota?.allocated_exposure_quota_usd || 0, 0)}</td>
            <td>${stratTags}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}">
                <strong>${n.fills_total}</strong> · ${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 2)}
            </td>
        </tr>`;
    }).join('') || `<tr><td colspan="8" class="muted">${t('正在等待 arb-worker 节点心跳注册...', 'Waiting for arb-worker nodes to register...')}</td></tr>`);

    setHtml('desk-fleet-failovers-tbody', renderFailoverRows(fl.recent_failovers));
}

function connectWebSocket() {
    if (wsReconnectTimer) {
        clearTimeout(wsReconnectTimer);
        wsReconnectTimer = null;
    }
    if (!sessionToken) return;
    const wsUrl = `${deskApiOrigin.replace(/^http/i, 'ws')}/ws?token=${encodeURIComponent(sessionToken)}`;
    let ws;
    try {
        ws = new WebSocket(wsUrl);
    } catch (_) {
        wsReconnectTimer = setTimeout(connectWebSocket, 1500);
        return;
    }
    activeWs = ws;

    ws.onopen = () => {
        wsConnected = true;
        updateWsBadgeText();
    };
    ws.onmessage = ev => {
        scheduleWsRawUpdate(ev.data);
    };
    ws.onclose = () => {
        if (activeWs === ws) activeWs = null;
        wsConnected = false;
        updateWsBadgeText();
        if (sessionToken) {
            wsReconnectTimer = setTimeout(connectWebSocket, 1500);
        }
    };
}

async function loadInitialDeskState() {
    const snap = await deskFetch('/api/desk/state');
    lastWsRenderMs = performance.now();
    renderDashboard(snap);
    connectWebSocket();
}

async function bootstrapDeskSession() {
    if (!sessionToken) {
        showLoginGate();
        return;
    }
    try {
        const me = await deskFetch('/api/desk/auth/me');
        if (!me.authenticated) {
            sessionToken = '';
            localStorage.removeItem(DESK_SESSION_STORAGE_KEY);
            showLoginGate();
            return;
        }
        enterAuthenticatedDesk({
            session_id: me.session_id,
            username: me.username,
            display_name: me.display_name,
            role: me.role
        });
        await loadInitialDeskState();
    } catch (_) {
        sessionToken = '';
        localStorage.removeItem(DESK_SESSION_STORAGE_KEY);
        showLoginGate();
    }
}

window.addEventListener('DOMContentLoaded', async () => {
    updateApiOriginBadge();
    applyAppearance();
    applyLanguage();
    await bootstrapDeskSession();
});
