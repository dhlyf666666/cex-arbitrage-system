let currentPortal = window.location.pathname.startsWith('/admin') ? 'admin' : 'desk';
let currentView = currentPortal === 'admin' ? 'adm-wizard' : 'desk-overview';
let currentLang = localStorage.getItem('arb_lang') || 'zh';
let simulatedRole = localStorage.getItem('arb_role') || 'super_admin';
let adminDarkTheme = localStorage.getItem('arb_admin_dark') === 'true';
let latestState = null;
let catalogSpecsCache = [];
let presetsCache = [];
let oppFilterType = 'all';
let bookFilterType = 'all';
let execFilterType = 'all';
let attrDimFilter = 'all';

const ADMIN_PAGE_META = {
    // ================= 实时观测端 (/desk · 8 个苹果 HIG 页面) =================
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
    // ================= 系统管理后台 (/admin · 13 个二级菜单页面) =================
    'adm-wizard': {
        path: '系统管理后台 / 快速开始 / 新手配置向导',
        title: '新手配置向导',
        desc: '按顺序完成「1. 添加交易所账户 → 2. 选择套利币对与深度 → 3. 开启套利策略」三步即可运行。'
    },
    'adm-accounts': {
        path: '系统管理后台 / 交易所与行情 / 交易所账户管理',
        title: '交易所账户管理',
        desc: '添加和管理 Binance、OKX、Bybit 账号、运行环境（模拟盘/测试网/实盘）、手续费率与 API 密钥。'
    },
    'adm-subscriptions': {
        path: '系统管理后台 / 交易所与行情 / 行情深度与订阅',
        title: '行情深度与订阅设置',
        desc: '选择使用一档极速行情 (BBO) 还是 5档 / 20档 / 50档深度，系统会自动限制连接数并退订没用到的币对。'
    },
    'adm-catalog': {
        path: '系统管理后台 / 交易所与行情 / 币种精度与充提',
        title: '币种下单精度与充提状态',
        desc: '查看和同步各交易所最小下单单位、合约面值乘数，以及管理某币种是否因充提维护而暂停跨所搬砖。'
    },
    'adm-rules': {
        path: '系统管理后台 / 套利规则与策略 / 套利币对管理',
        title: '套利币对管理',
        desc: '配置系统只允许套利哪些币对、每个币对在哪些交易所账户之间交易、使用什么行情深度以及最低利润要求。'
    },
    'adm-instances': {
        path: '系统管理后台 / 套利规则与策略 / 套利策略管理',
        title: '套利策略管理',
        desc: '启用、暂停或编辑具体的套利策略，支持从「模拟试跑（不真下单）」安全切换到「小额实盘」与「正式全额运行」。'
    },
    'adm-backtest': {
        path: '系统管理后台 / 套利规则与策略 / 策略历史回测',
        title: '策略历史回测',
        desc: '输入您的服务器延迟与手续费率，模拟测试策略能否在扣除延迟滑落后稳定盈利。'
    },
    'adm-treasury': {
        path: '系统管理后台 / 资金与对冲管理 / 跨所资金与划转',
        title: '跨所资金调拨与在途保护',
        desc: '在交易所之间划转平衡资金，系统自动挑选最便宜的开放转账网络，并在到账前保护总资产不误触亏损停机。'
    },
    'adm-hedge': {
        path: '系统管理后台 / 资金与对冲管理 / 现货底仓保值对冲',
        title: '现货底仓保值对冲',
        desc: '用等量 1 倍合约空单锁住现货库存价值，防止大盘暴跌导致手里的现货贬值。'
    },
    'adm-risk': {
        path: '系统管理后台 / 风控与消息通知 / 风控限额设置',
        title: '风控安全限额设置',
        desc: '设置单笔最大下单金额、每日最大亏损自动停机金额，以及防假差价、防稳定币脱锚等安全红线。'
    },
    'adm-alerts': {
        path: '系统管理后台 / 风控与消息通知 / 消息通知设置',
        title: '飞书 / Telegram / Slack 告警通知',
        desc: '配置群机器人通知，当发生单边异常平仓或触发风控停机时第一时间推送到您的手机。'
    },
    'adm-users': {
        path: '系统管理后台 / 系统与权限管理 / 角色与账号权限',
        title: '后台账号与角色权限管理',
        desc: '通过超级管理员、风控总监、交易操作员、只读观察员四级角色分工，防止误操作与越权改参数。'
    },
    'adm-system': {
        path: '系统管理后台 / 系统与权限管理 / 配置备份与操作日志',
        title: '配置历史备份回滚与操作日志',
        desc: '每次修改配置都会自动保存历史版本，改错参数可随时一键恢复到之前的任意版本。'
    }
};

const I18N = {
    zh: {
        brand_sub: '多交易所量化套利系统',
        portal_desk: '实时观测端',
        portal_admin: '系统管理后台',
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
        g_start: '快速开始',
        m_wizard: '新手配置向导',
        g_ex: '交易所与行情',
        m_accounts: '交易所账户管理',
        m_subs: '行情深度与订阅',
        m_catalog: '币种精度与充提',
        g_rule: '套利规则与策略',
        m_rules: '套利币对管理',
        m_inst: '套利策略管理',
        m_backtest: '策略历史回测',
        g_fund: '资金与对冲管理',
        m_treasury: '跨所资金与划转',
        m_hedge: '现货底仓保值对冲',
        g_risk: '风控与消息通知',
        m_risk: '风控限额设置',
        m_alerts: '消息通知设置',
        g_sys: '系统与权限管理',
        m_users: '角色与账号权限',
        m_system: '配置备份与操作日志'
    },
    en: {
        brand_sub: 'Multi-CEX Arbitrage Platform',
        portal_desk: 'Observation Desk',
        portal_admin: 'Admin Backend',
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
        g_start: 'Quick Start',
        m_wizard: 'Setup Guide',
        g_ex: 'Exchanges & Market Data',
        m_accounts: 'Exchange Accounts',
        m_subs: 'Market Depth Settings',
        m_catalog: 'Coin Precision & Wallets',
        g_rule: 'Arbitrage Rules & Strategies',
        m_rules: 'Trading Pairs Rules',
        m_inst: 'Strategy Management',
        m_backtest: 'Strategy Backtest',
        g_fund: 'Funds & Hedging',
        m_treasury: 'Cross-Exchange Transfers',
        m_hedge: 'Spot Inventory Hedge',
        g_risk: 'Risk & Notifications',
        m_risk: 'Risk Limits',
        m_alerts: 'Webhook Notifications',
        g_sys: 'System & Permissions',
        m_users: 'Roles & Accounts',
        m_system: 'Config Backup & Audit Logs'
    }
};

const DEPTH_LABELS = {
    bbo: '一档极速 (BBO)',
    l2_top5: '5档深度 (标准)',
    l2_top20: '20档深度 (防滑点)',
    l2_incremental50: '50档全深度'
};

const STAGE_LABELS = {
    backtest: '仅回测',
    shadow_paper: '模拟试跑 (不真下单)',
    canary_live: '小额验证 ($250上限)',
    production_live: '正式全额运行'
};

const ARCH_LABELS = {
    spatial_taker_taker: '跨所现货双边吃单套利',
    spatial_maker_taker: '跨所一挂一吃返佣套利',
    derivatives_funding_lifecycle: '期现对冲吃资金费率',
    auto_graph_triangular: '单交易所三角循环套利',
    vip_volume_rebalance_assist: 'VIP 刷量与零费率搬仓'
};

const STRATEGY_GUIDES = {
    spatial_taker_taker: {
        title: '跨所现货双边同时吃单套利（跨所极速搬砖）',
        badge: '高频主流 · 无敞口瞬时锁利',
        badgeCls: 'tag-cyan',
        shortTip: '两家交易所出现差价时毫秒级一买一卖同时吃单，无需等待链上提币，瞬间赚取扣费净差价。',
        overview: '当同一个币在 A 交易所卖一价显著低于 B 交易所买一价，且差价足以覆盖「双边吃单手续费 + 盘口深度滑点 + 您的最低净利门槛」时，系统在 1 毫秒内向两家交易所并发发出 IOC 立即成交单（低价所买入、高价所同时卖出等量底仓），总持币数量不变，账户里的 USDT 直接变多。',
        mechanism: '<strong>并发双腿吃单（Taker + Taker）：</strong> 不走缓慢的区块链提币搬砖（链上提币动辄几分钟，价格早就变了），而是靠预先在两边放好的底仓<strong>同一瞬间低买高卖</strong>。系统会根据您选的 5档/20档深度自动算出整笔订单吃下去的真实均价（VWAP），只有扣完双边手续费还净赚才会开火。',
        mathExample: '<strong>真实算账实例：</strong> 假设某秒 ETH 在币安卖价为 <strong>$3,418.00</strong>，同时在 Bybit 买价冲到 <strong>$3,424.80</strong>（毛差价 $6.80，约 <strong>19.9 bps</strong> / 0.199%）。按单笔 $2,000 下单：币安吃单费 7.5 bps ($1.50) + Bybit 吃单费 8.0 bps ($1.60) + 预估滑点 1.0 bps ($0.20) = 总成本 $3.30。双边瞬间成交后，<strong>单笔落袋净赚 +$0.68</strong>，全程耗时不到 10 毫秒。',
        preparation: '<strong>开启前账户必须准备什么？</strong><br/>1. 必须在参与套利的两个交易所都放有<strong>「一半 USDT + 一半对应现货底仓（如 BTC/ETH/SOL）」</strong>，否则高价所没币可卖；<br/>2. 如果担心手里的现货底仓随大盘下跌亏钱，请到左侧<strong>【现货底仓保值对冲】</strong>一键开出等量 1 倍合约空单锁死底仓美元价值；<br/>3. 若未开启 BNB/OKB 抵扣手续费，系统会自动在买入端多买千分之一补齐扣币，防止仓位失衡。',
        bestMarket: '<strong>最佳赚钱行情与深度建议：</strong><br/>• <strong>最赚钱时段</strong>：非农/CPI 数据发布、大盘急拉急跌插针、市场剧烈波动导致各所价格不同步时；<br/>• <strong>推荐币对与深度</strong>：BTC、ETH、SOL 等盘口极厚的主流币选 <strong>一档极速 (BBO)</strong> 或 <strong>5 档深度</strong> 抢速度；挂单较薄的山寨币务必选 <strong>20 档深度</strong> 防吃穿盘口。',
        riskShield: '<strong>潜在风险与系统自动兜底机制：</strong><br/>• <strong>单边踏空（A 买到了、B 没卖掉）</strong>：系统内置毫秒级<strong>单边失败自动平仓回滚</strong>，立刻把已买到的币原所平掉，绝不让您裸持仓位扛暴跌；<br/>• <strong>暂停充提假差价陷阱</strong>：某所停止充提会导致价格虚高/虚低，系统检测到差价异常（如 >3.5%）或钱包维护时自动拒单拦截；<br/>• <strong>单边币卖光</strong>：两边余额失衡后系统会自动调高反向套利优先级把币搬回来，也可在【跨所资金与划转】走低费链调拨。',
        paramAdvice: '<strong>参数填写建议：</strong><br/>• <strong>最低净利要求</strong>：建议填 <strong>3.5 ~ 6.0 bps</strong>（注意：系统已自动减掉手续费，这里填的是扣完手续费后还必须净赚的万分比）；<br/>• <strong>单笔下单金额</strong>：主流币建议 <strong>$1,000 ~ $5,000</strong>，山寨币建议 <strong>$300 ~ $1,200</strong>。'
    },
    spatial_maker_taker: {
        title: '跨所一挂一吃返佣套利（低费率做市对冲搬砖）',
        badge: '高胜率 · 省一半手续费或拿返佣',
        badgeCls: 'tag-positive',
        shortTip: '先在低费率/负费率交易所挂限价单（享返佣或低费），成交瞬间立即去另一所吃单对冲锁利。',
        overview: '普通双边吃单要付两份较贵的吃单手续费（合计约 15 bps），导致日常大量 8~14 bps 的小差价吃不到。本策略改为「一所贴盘口挂限价单（Maker）+ 被市场吃掉成交的瞬间立刻去另一所市价吃单对冲（Taker）」，手续费成本直接砍半甚至拿交易所负费率返佣，每天可捕捉的机会数量通常是双吃策略的 3~5 倍！',
        mechanism: '<strong>被动挂单（Post-Only Maker）+ 毫秒级主动对冲（IOC Taker）：</strong> 系统实时盯住深度最深的主导交易所（如币安）价格，在跟随交易所（如 Bybit / OKX）自动挂出带有目标价差的只做 Maker 限价单。若主导所价格反向移动则毫秒级撤单重挂；一旦挂单被别人吃掉成交，立即在主导所发出反向吃单把敞口平掉。',
        mathExample: '<strong>真实算账实例：</strong> 假设您在 Bybit 做市子号拥有 <strong>-0.5 bps 挂单负费率返佣</strong>，币安吃单费为 7.5 bps，两边总手续费成本仅 <strong>7.0 bps</strong>（比双吃省下一半以上！）。当两所之间出现常见的 <strong>11.5 bps</strong> 日常微差价时，挂单成交并完成币安对冲，每 $1,000 本金即可稳赚 <strong>4.5 bps (+$0.45)</strong>，积少成多极其可观。',
        preparation: '<strong>开启前账户必须准备什么？</strong><br/>1. 两个交易所同样需要备有 USDT 与对应币种底仓（或开通<strong>统一保证金账户 UTA</strong> 共享跨币种保证金）；<br/>2. 强烈建议将挂单端放在<strong>挂单费率最低（Maker 费率低或负费率返佣）</strong>的交易所账户，对冲端放在盘口最厚的币安或欧易。',
        bestMarket: '<strong>最佳赚钱行情与深度建议：</strong><br/>• <strong>最赚钱时段</strong>：24 小时日常横盘震荡市、温和波动行情（双吃策略没机会时，一挂一吃依然在高频成交）；<br/>• <strong>推荐币对与深度</strong>：SOL、ARB、XRP、DOGE 等波动活跃币种；行情深度推荐 <strong>20 档盘口深度 (L2-20档)</strong>，确保对冲端盘口足够厚。',
        riskShield: '<strong>潜在风险与系统自动兜底机制：</strong><br/>• <strong>挂单成交瞬间大盘单边暴冲</strong>：若突发大瀑布打穿挂单，去另一所对冲可能滑点。系统通过实时监控主导所盘口，价格异动先一步撤单；一旦成交则 100% 强制立即对冲绝不留过夜敞口。',
        paramAdvice: '<strong>参数填写建议：</strong><br/>• <strong>最低净利要求</strong>：建议填 <strong>4.0 ~ 8.0 bps</strong>（留出 1~2 bps 应对对冲腿微滑点的安全垫）；<br/>• <strong>单笔下单金额</strong>：建议设小而高频，单笔 <strong>$300 ~ $1,500</strong> 最易瞬间全额对冲。'
    },
    derivatives_funding_lifecycle: {
        title: '期现对冲吃资金费率策略（买现货 + 空合约稳健收息）',
        badge: '稳健大资金 · 不怕币价涨跌稳收息',
        badgeCls: 'tag-positive',
        shortTip: '买入现货同时做空等量 1~3 倍永续合约，币价涨跌盈亏完全相抵，每 8 小时稳收多头支付的资金费利息。',
        overview: '这是量化机构最核心的大资金稳健生息策略（俗称 Cash & Carry 期现套利）。当市场看多情绪浓厚时，永续合约多头每 8 小时（部分币种每 4 小时）都要向空头支付一笔资金费利息（折合年化常达 15%~80%+）。系统买入现货的同时开出完全等量的永续合约空单：币涨时现货赚的钱刚好等于空单亏的钱；币跌时空单赚的钱刚好补上现货跌的钱——本金纹丝不动，每 8 小时白拿利息！',
        mechanism: '<strong>同账户 Delta 中性建仓 + 自动收息 + 费率转负自动平仓：</strong> 系统实时扫描全市场资金费率年化收益，并且计算「赚回建仓双边手续费需要几天（回本天数）」。只有年化足够高且回本天数短（如 < 3 天）才分批建仓；持仓期间持续收息，一旦资金费率连续转负（变成空头倒贴钱），系统自动同步卖出现货 + 平掉合约空单落袋离场。',
        mathExample: '<strong>真实算账实例：</strong> 投入 <strong>$10,000 USDT</strong> 在欧易统一账户做 SOL 期现套利：买 $6,700 SOL 现货 + 2 倍杠杆做空等量 $6,700 SOL 永续合约（建仓双边总手续费约 $9.30）。若当时 SOL 每 8 小时资金费率为 <strong>+0.05%</strong>（一天收 3 次即每日 0.15%，折合年化 <strong>54.7%</strong>），每天可净收利息 <strong>+$10.05</strong> —— 建仓不到 1 天就赚回手续费，持仓 30 天即可无惧涨跌稳赚约 <strong>+$290</strong>！',
        preparation: '<strong>开启前账户必须准备什么？（最省心！）</strong><br/>1. <strong>只需要在单家交易所账户里放纯 USDT 即可</strong>，不需要提前买任何现货底仓，也不需要跨交易所搬钱；<br/>2. <strong>强烈推荐使用欧易 (OKX) 或 Bybit 的「统一保证金账户 (UTA)」</strong>：买进来的现货可以直接充当合约空单的保证金，抗暴涨能力比普通分仓账户高出一倍以上！',
        bestMarket: '<strong>最佳赚钱行情与深度建议：</strong><br/>• <strong>最赚钱时段</strong>：牛市、反弹行情或热门币种资金费率持续为正（观测端【实时盘口与费率】标有绿色「高息推荐」、年化 > 25%）的阶段；<br/>• <strong>推荐深度</strong>：对毫秒延迟不敏感，选默认的 <strong>5 档盘口深度 (L2-5档)</strong> 即可精准控制建仓均价。',
        riskShield: '<strong>潜在风险与系统自动兜底机制：</strong><br/>• <strong>币价单日暴涨导致空单强平风险</strong>：系统内置 <strong>15% 强平安全距离红线</strong>，实时监控合约强平价；一旦距离强平不足 15%，自动双边减仓释放保证金，绝不让合约单腿爆仓；<br/>• <strong>ADL 自动减仓风险</strong>：实时监控交易所 5 格 ADL 指示灯，亮起 4 格高危灯时立即发出告警提示移仓。',
        paramAdvice: '<strong>参数填写建议：</strong><br/>• <strong>单笔下单金额</strong>：适合中大资金配置，可设 <strong>$1,000 ~ $10,000</strong>；<br/>• <strong>最低净利要求 / 年化门槛</strong>：保持默认 5~10 bps 基差保护，优先挑选每 8h 费率 > 0.02%（年化 > 22%）的币对。'
    },
    auto_graph_triangular: {
        title: '单交易所自动有向图三角循环套利（单所闭环换币）',
        badge: '单所纯 USDT 即可跑 · 零跨所风险',
        badgeCls: 'tag-warning',
        shortTip: '在同一家交易所内自动用 USDT → 币A → 币B → 换回 USDT，吃交叉交易对（如 ETH/BTC）的瞬间汇率定价偏差。',
        overview: '完全不需要在多家交易所开户，只用一家交易所（如币安）里的纯 USDT 就能跑！市场暴涨暴跌时，USDT 主盘（BTC/USDT、ETH/USDT）反应极快，但币币交叉盘（如 ETH/BTC、SOL/BTC、SOL/ETH）往往慢半拍出现汇率偏离。系统内置有向图搜索算法，自动发现全所三角闭环并在几毫秒内连续完成三次换币，拿 USDT 出发、最终收回更多的 USDT！',
        mechanism: '<strong>有向图三腿闭环（USDT → A → B → USDT）：</strong> 系统自动扫描所内所有交易对构建汇率闭环图，实时计算 `第1腿买价 × 第2腿交叉汇率 × 第3腿卖价`，并严格扣除<strong>三次交易手续费总和 + 三腿最小下单精度取整损耗</strong>。只有三步走完回到手里的 USDT 确定比出发时多，才会触发执行。',
        mathExample: '<strong>真实算账实例：</strong> 币安账户投入 <strong>$1,000.00 USDT</strong>。某秒 BTC 急拉导致 ETH/BTC 交叉盘滞后偏离 <strong>34 bps (0.34%)</strong>：系统瞬间执行 ① 1,000 USDT 买 BTC → ② 拿 BTC 换入被低估的 ETH → ③ 把 ETH 卖回 USDT。币安开启 BNB 抵扣后单次手续费 6.75 bps，三步合计手续费 20.25 bps ($2.02)，三步走完账户收回 <strong>1,001.37 USDT</strong>，单次闭环净赚 <strong>+$1.37</strong>，手里不留任何山寨币！',
        preparation: '<strong>开启前账户必须准备什么？（零门槛！）</strong><br/>1. <strong>只需在单家交易所（强烈推荐交叉交易对最丰富的币安 Binance）放纯 USDT 即可</strong>；<br/>2. <strong>强烈建议开启 BNB 平台币抵扣手续费或使用 VIP 账号</strong>：因为三角套利一轮要付 3 次手续费，手续费每省 0.02%，每天能吃到的三角机会数量就会翻倍！',
        bestMarket: '<strong>最佳赚钱行情与深度建议：</strong><br/>• <strong>最赚钱时段</strong>：BTC 或 ETH 突然快速拉升/跳水，带动山寨币交叉汇率（SOL/BTC、ETH/BTC、BNB/BTC）剧烈重定价的时刻；<br/>• <strong>推荐深度</strong>：交叉盘挂单通常比 USDT 盘薄，推荐选 <strong>5 档或 20 档盘口深度</strong> 精准测算三腿最小可成交木桶短板量。',
        riskShield: '<strong>潜在风险与系统自动兜底机制：</strong><br/>• <strong>前两步成交后第三步价格跳走</strong>：系统立即触发闭环应急回退，将中间持有的过渡币直接市价兑回 USDT，绝不长期滞留币种敞口；<br/>• <strong>换币产生的几美分碎币尾数</strong>：可在观测端【成交记录与碎币】页面点击「一键把碎币换成 USDT」随时清理干净。',
        paramAdvice: '<strong>参数填写建议：</strong><br/>• <strong>最低净利要求</strong>：建议填 <strong>4.5 ~ 8.0 bps</strong>（系统已自动扣完 3 次手续费，此处为三步走完后的纯净利门槛）；<br/>• <strong>单笔下单金额</strong>：交叉盘流动性适中，单笔建议控制在 <strong>$500 ~ $2,500</strong> 最稳妥。'
    },
    vip_volume_rebalance_assist: {
        title: 'VIP 等级刷量与零费率平衡搬仓策略（调仓与降费辅助）',
        badge: '进阶辅助 · 零成本搬平仓位 & 冲 VIP 降费率',
        badgeCls: 'tag',
        shortTip: '利用两边价格持平的不亏钱机会，零提币费把失衡的 U 和币反向搬平，或零磨损累计交易量冲刺交易所 VIP 低费率。',
        overview: '这不是单纯用来赚大差价的主攻策略，而是成熟套利团队必不可少的「后勤降本神器」！它专门干两件事：① 当跨所搬砖导致「A 所只剩币没 U、B 所只剩 U 没币」时，不用花钱去链上提币也不用苦等确认，只要两所价格持平不亏钱就自动反向交易把仓位搬回平衡；② 在保本微利（0~1 bps）点位安全累计 30 天交易量，帮您的账号晋升交易所 VIP 等级，从而大幅降低所有主力策略的手续费！',
        mechanism: '<strong>保本微利触发（0 磨损对倒调仓）：</strong> 系统实时检查您在各交易所的现货库存偏斜度，仅在「需要把仓位搬回平衡的方向」或「零手续费活动币对」上，当扣完手续费净利 ≥ 0.0~0.5 bps（确保不亏钱）时自动成交。',
        mathExample: '<strong>真实算账实例：</strong> 假设您币安跑了一上午搬砖后，ETH 全卖到了币安（剩 U）、Bybit 买满了 ETH（缺 U）。传统做法要提币并暂停套利 15 分钟；开启本策略后，只要出现 Bybit 比币安贵 15.5 bps（刚好覆盖手续费打平），系统自动在币安买回 ETH、Bybit 卖出 ETH —— <strong>一分钱提币费没花、一秒钟没停机，两边库存自动恢复 50:50 满血状态</strong>，同时白赚了双向交易量！',
        preparation: '<strong>开启前账户必须准备什么？</strong><br/>• 双所备有日常套利用的 USDT 与主流币现货库存；若专门用于冲刺 VIP 交易量，优先勾选 BTC/USDT、ETH/USDT 或交易所官方免手续费交易对。',
        bestMarket: '<strong>最佳适用行情与深度建议：</strong><br/>• <strong>适用时段</strong>：行情平稳震荡期（严禁在极端暴跌插针时盲目刷量）；<br/>• <strong>推荐深度</strong>：选 <strong>5 档盘口深度 (L2-5档)</strong> 确保吃单零滑点。',
        riskShield: '<strong>潜在风险与系统自动兜底机制：</strong><br/>• 受策略每日最大手续费预算与全局风控红线双重约束，一旦出现连续滑点或回撤立即自动暂停，绝不会因刷量失控亏钱。',
        paramAdvice: '<strong>参数填写建议：</strong><br/>• <strong>最低净利要求</strong>：可设为 <strong>0.1 ~ 1.0 bps</strong>（保本微赚即可触发搬仓）；<br/>• <strong>单笔下单金额</strong>：建议 <strong>$500 ~ $2,000</strong> 小单多频平滑搬仓。'
    }
};

function buildStrategyGuideHtml(archKey) {
    const g = STRATEGY_GUIDES[archKey] || STRATEGY_GUIDES.spatial_taker_taker;
    return `
        <div class="guide-hero">
            <div class="guide-hero-top">
                <span class="guide-hero-title">${g.title}</span>
                <span class="tag ${g.badgeCls}">${g.badge}</span>
            </div>
            <div class="guide-hero-summary">${g.overview}</div>
        </div>
        <div class="guide-grid">
            <div class="guide-card">
                <div class="guide-card-title">① 底层执行机制（怎么买卖的？）</div>
                <div class="guide-card-body">${g.mechanism}</div>
            </div>
            <div class="guide-card">
                <div class="guide-card-title">② 真实算账举例（一单怎么算净赚？）</div>
                <div class="guide-card-body">${g.mathExample}</div>
            </div>
            <div class="guide-card">
                <div class="guide-card-title">③ 账户与底仓准备（开启前必看！）</div>
                <div class="guide-card-body">${g.preparation}</div>
            </div>
            <div class="guide-card">
                <div class="guide-card-title">④ 最佳适用行情与深度档位建议</div>
                <div class="guide-card-body">${g.bestMarket}</div>
            </div>
            <div class="guide-card">
                <div class="guide-card-title">⑤ 潜在风险与系统自动兜底保护</div>
                <div class="guide-card-body">${g.riskShield}</div>
            </div>
            <div class="guide-card">
                <div class="guide-card-title">⑥ 核心参数填写建议（bps 与金额）</div>
                <div class="guide-card-body">${g.paramAdvice}</div>
            </div>
        </div>
    `;
}

function selectInlineStrategyGuide(archKey) {
    document.querySelectorAll('#seg-strategy-guide .inline-seg-btn').forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-arch') === archKey);
    });
    const wrap = document.getElementById('inline-strategy-guide-wrap');
    const foldBtn = document.getElementById('btn-fold-guide');
    if (wrap && wrap.classList.contains('hidden')) {
        wrap.classList.remove('hidden');
        if (foldBtn) foldBtn.textContent = '收起说明书 ▴';
    }
    const body = document.getElementById('inline-strategy-guide-body');
    if (body) body.innerHTML = buildStrategyGuideHtml(archKey);
}

function toggleInlineStrategyGuide() {
    const wrap = document.getElementById('inline-strategy-guide-wrap');
    const btn = document.getElementById('btn-fold-guide');
    if (!wrap) return;
    const nowHidden = wrap.classList.toggle('hidden');
    if (btn) btn.textContent = nowHidden ? '展开策略说明书 ▾' : '收起说明书 ▴';
}

function renderModalStrategyGuide(archKey) {
    document.querySelectorAll('#modal-seg-strategy-guide .inline-seg-btn').forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-arch') === archKey);
    });
    const el = document.getElementById('modal-strategy-guide-content');
    if (el) el.innerHTML = buildStrategyGuideHtml(archKey);
}

function openStrategyGuideModal(archKey, customTitle) {
    const key = STRATEGY_GUIDES[archKey] ? archKey : 'spatial_taker_taker';
    const titleEl = document.getElementById('modal-guide-title');
    if (titleEl) {
        titleEl.textContent = customTitle ? `策略详解 Tips：${customTitle}` : '套利策略原理与实操配置详解';
    }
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

async function apiFetch(url, options = {}) {
    const headers = Object.assign({
        'Content-Type': 'application/json',
        'X-Simulated-Role': simulatedRole,
        'X-Admin-Actor': simulatedRole
    }, options.headers || {});
    const res = await fetch(url, Object.assign({}, options, { headers }));
    const data = await res.json().catch(() => ({}));
    if (!res.ok || data.ok === false) {
        throw new Error(data.error || data.message || `请求失败 (${res.status})`);
    }
    return data;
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
    if (currentLang !== 'zh') return raw;
    if (key.includes('spatial')) return '跨所现货搬砖';
    if (key.includes('funding')) return '期现吃资金费';
    if (key.includes('triangular')) return '单所三角循环';
    if (key.includes('maker')) return '一挂一吃返佣';
    return localizeName(raw);
}

function strategyTagClass(raw) {
    const key = String(raw || '').toLowerCase();
    if (key.includes('funding')) return 'tag-positive';
    if (key.includes('triangular')) return 'tag-warning';
    return 'tag-cyan';
}

function localizeTradeSummary(raw) {
    if (!raw || currentLang !== 'zh') return raw || '';
    return String(raw)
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
    if (currentLang !== 'zh') return sev;
    if (s === 'critical') return '严重告警';
    if (s === 'warning') return '风险提醒';
    return '系统通知';
}

function applyAppearance() {
    document.documentElement.dataset.theme = adminDarkTheme ? 'dark' : 'light';
    const btn = document.getElementById('btn-admin-theme');
    if (btn) {
        btn.textContent = adminDarkTheme ? '浅色外观' : '深色外观';
    }
}

function toggleAdminTheme() {
    adminDarkTheme = !adminDarkTheme;
    localStorage.setItem('arb_admin_dark', String(adminDarkTheme));
    applyAppearance();
}

function toggleSimDrawer() {
    const drawer = document.getElementById('sim-drill-drawer');
    const btn = document.getElementById('btn-toggle-drills');
    if (!drawer) return;
    const willOpen = drawer.classList.contains('hidden');
    if (willOpen && currentView !== 'desk-overview') {
        switchView('desk-overview');
    }
    drawer.classList.toggle('hidden', !willOpen);
    if (btn) btn.textContent = willOpen ? '收起演练工具 ▴' : '模拟演练工具 ▾';
}

function setInlineSegActive(containerId, val) {
    document.querySelectorAll(`#${containerId} .inline-seg-btn`).forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-val') === val);
    });
}

function setOppFilter(val) {
    oppFilterType = val;
    setInlineSegActive('seg-opp-filter', val);
    if (latestState) renderOpportunities(latestState.recent_opportunities, latestState.stats.opportunities_detected);
}

function setBookFilter(val) {
    bookFilterType = val;
    setInlineSegActive('seg-book-filter', val);
    if (latestState) renderBooksAndFunding(latestState.books, latestState.funding);
}

function setExecFilter(val) {
    execFilterType = val;
    setInlineSegActive('seg-exec-filter', val);
    if (latestState) renderOmsAndTriangles(latestState.dust, latestState.discovered_triangles, latestState.recent_executions);
}

function setAttrDim(val) {
    attrDimFilter = val;
    setInlineSegActive('seg-attr-dim', val);
    if (latestState) renderWaterfallAndDecay(latestState.waterfall, latestState.alpha_decay);
}

function switchPortal(portal) {
    currentPortal = portal;
    const shell = document.getElementById('app-shell');
    const deskNav = document.getElementById('nav-portal-desk');
    const admNav = document.getElementById('nav-portal-admin');
    const bDesk = document.getElementById('btn-portal-desk');
    const bAdm = document.getElementById('btn-portal-admin');
    const deskActions = document.getElementById('desk-header-actions');
    const rbacHint = document.getElementById('rbac-hint');

    if (portal === 'admin') {
        shell.classList.add('admin-mode');
        deskNav.classList.add('hidden');
        admNav.classList.remove('hidden');
        if (deskActions) deskActions.classList.add('hidden');
        if (rbacHint) rbacHint.classList.remove('hidden');
        bDesk.className = 'portal-tab';
        bAdm.className = 'portal-tab active-admin';
        if (!currentView.startsWith('adm-')) switchView('adm-wizard');
        else updateAdminHeader(currentView);
        if (window.history && window.location.pathname !== '/admin') {
            window.history.replaceState({}, '', '/admin');
        }
        refreshAdminExtras();
    } else {
        shell.classList.remove('admin-mode');
        admNav.classList.add('hidden');
        deskNav.classList.remove('hidden');
        if (deskActions) deskActions.classList.remove('hidden');
        if (rbacHint) rbacHint.classList.add('hidden');
        bAdm.className = 'portal-tab';
        bDesk.className = 'portal-tab active-desk';
        if (!currentView.startsWith('desk-')) switchView('desk-overview');
        else updateAdminHeader(currentView);
        if (window.history && window.location.pathname !== '/desk') {
            window.history.replaceState({}, '', '/desk');
        }
    }
}

function updateAdminHeader(viewId) {
    const meta = ADMIN_PAGE_META[viewId];
    if (!meta) return;
    document.getElementById('adm-breadcrumb-path').textContent = meta.path;
    document.getElementById('adm-page-title').textContent = meta.title;
    document.getElementById('adm-page-desc').textContent = meta.desc;
}

function switchView(viewId) {
    currentView = viewId;
    document.querySelectorAll('.view-pane').forEach(p => p.classList.remove('active'));
    const target = document.getElementById(`view-${viewId}`);
    if (target) target.classList.add('active');

    document.querySelectorAll('.side-btn').forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-view') === viewId);
    });

    updateAdminHeader(viewId);
    if (viewId.startsWith('adm-')) {
        refreshAdminExtras();
    }
}

function toggleLanguage() {
    currentLang = currentLang === 'zh' ? 'en' : 'zh';
    localStorage.setItem('arb_lang', currentLang);
    applyLanguage();
    if (latestState) renderDashboard(latestState);
}

function applyLanguage() {
    const dict = I18N[currentLang] || I18N.zh;
    document.querySelectorAll('[data-i18n]').forEach(el => {
        const k = el.getAttribute('data-i18n');
        if (dict[k]) el.textContent = dict[k];
    });
    updateRbacHint();
}

function changeSimulatedRole(role) {
    simulatedRole = role;
    localStorage.setItem('arb_role', role);
    updateRbacHint();
    const names = {
        super_admin: '超级管理员 (全部权限)',
        risk_officer: '风控总监 (可改最高风控红线)',
        quant_operator: '交易操作员 (不可突破风控红线)',
        viewer: '只读观察员 (禁止任何修改)'
    };
    showToast(`已切换当前操作身份为：${names[role] || role}`);
}

function updateRbacHint() {
    const labels = {
        super_admin: '当前权限：超级管理员（可配置全部菜单与 API 密钥）',
        risk_officer: '当前权限：风控总监（可设置最高风控红线，不可改 API 私钥）',
        quant_operator: '当前权限：交易操作员（可配置币对与策略，不可突破风控红线）',
        viewer: '当前权限：只读观察员（仅允许浏览，点击任何保存按钮将被拒绝）'
    };
    const el = document.getElementById('rbac-hint');
    if (el) el.textContent = labels[simulatedRole] || labels.super_admin;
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

function renderDashboard(s) {
    latestState = s;
    const st = s.stats;
    const rk = s.risk;
    const tr = s.treasury;

    document.getElementById('side-cfg-ver').textContent = `v${st.config_version}`;
    document.getElementById('side-ws-saved').textContent = `${s.subscriptions.bandwidth_saved_pct}% (${s.subscriptions.active_topics_count}流)`;
    document.getElementById('side-uptime').textContent = `${st.uptime_secs}s`;

    document.getElementById('badge-exec-mode').textContent = `模式: ${st.execution_mode === 'live' ? '实盘交易' : '安全模拟盘'}`;
    document.getElementById('badge-feed-mode').textContent = `行情: ${st.feed_mode === 'live' ? '纯实盘WS' : '实盘优先自动混合'}`;
    document.getElementById('btn-pause').textContent = st.engine_paused ? '恢复自动下单' : '暂停自动下单';

    document.getElementById('badge-opps').textContent = st.opportunities_detected;
    document.getElementById('badge-topics').textContent = s.subscriptions.active_topics_count;
    document.getElementById('badge-positions').textContent = st.open_positions_count;
    document.getElementById('badge-execs').textContent = s.recent_executions.length;
    document.getElementById('badge-accounts').textContent = s.accounts.length;
    document.getElementById('badge-instances').textContent = s.instances.length;

    const alBadge = document.getElementById('badge-alerts');
    alBadge.textContent = st.unacknowledged_alerts_count;
    alBadge.className = st.unacknowledged_alerts_count > 0 ? 'nav-count alert' : 'nav-count';

    const gwEl = document.getElementById('gateway-pills');
    gwEl.innerHTML = s.venue_health.map(v => {
        const isolated = (rk.isolated_venues || []).includes(v.exchange);
        const cls = isolated ? 'tag-negative' : (v.status === 'LIVE_WS' ? 'tag-positive' : 'tag-warning');
        const label = isolated ? '已临时隔离' : (v.status === 'LIVE_WS' ? '实盘行情正常' : '模拟行情运行');
        return `<span class="tag ${cls}">${v.exchange.toUpperCase()}: ${label}</span>`;
    }).join('');

    const pegEl = document.getElementById('peg-strip');
    if (pegEl) {
        pegEl.textContent = `USDC: ${rk.usdc_usdt_peg} · FDUSD: ${rk.fdusd_usdt_peg} (${rk.stablecoin_peg_healthy ? '锚定正常' : '脱锚警报!'})`;
        pegEl.className = rk.stablecoin_peg_healthy ? 'tag tag-positive' : 'tag tag-negative';
    }

    const cb = document.getElementById('cb-banner');
    if (rk.circuit_breaker_active) {
        cb.classList.add('visible');
        document.getElementById('cb-reason').textContent = `紧急风控停机中：${rk.circuit_breaker_reason || '手动停机'}`;
    } else {
        cb.classList.remove('visible');
    }

    // Desk Hero KPIs & Apple Progress Bars
    document.getElementById('kpi-nav').textContent = `$${fmtNum(tr.total_protected_nav_usd, 2)}`;
    document.getElementById('kpi-inflight').textContent = `账户余额: $${fmtNum(tr.wallet_equity_usd, 0)} · 提币在途: $${fmtNum(tr.in_flight_usd, 0)}`;

    const pnlVal = Number(st.cumulative_pnl_usd);
    const pnlEl = document.getElementById('kpi-pnl');
    pnlEl.textContent = `${pnlVal >= 0 ? '+' : ''}$${fmtNum(pnlVal, 4)}`;
    pnlEl.className = `kpi-value ${pnlVal >= 0 ? 'pos' : 'neg'}`;
    document.getElementById('kpi-fees').textContent = `累计交易手续费: $${fmtNum(st.cumulative_fees_usd, 4)}`;

    document.getElementById('kpi-winrate').textContent = `${st.win_rate_pct}%`;
    document.getElementById('kpi-pf').textContent = `盈亏比: ${st.profit_factor} · 理论利润捕获率: ${st.edge_capture_ratio_pct}%`;

    const survPct = Math.max(0, Math.min(100, Number(s.alpha_decay.survival_rate_50ms_pct || 0)));
    document.getElementById('kpi-decay').textContent = `${s.alpha_decay.survival_rate_50ms_pct}%`;
    document.getElementById('kpi-decay-sub').textContent = `50毫秒后平均滑落: ${s.alpha_decay.avg_decay_50ms_bps} bps`;
    const barSurv = document.getElementById('bar-survival');
    if (barSurv) {
        barSurv.style.width = `${survPct}%`;
        barSurv.className = `progress-fill ${survPct >= 75 ? 'green' : (survPct >= 45 ? 'amber' : 'red')}`;
    }

    document.getElementById('kpi-fills').textContent = `${st.trades_filled} / ${st.trades_rolled_back}`;
    document.getElementById('kpi-lat').textContent = `平均双边执行耗时: ${st.avg_latency_us} 微秒`;

    const ddVal = Number(st.max_drawdown_usd || 0);
    const ddCap = Math.max(1, Number(rk.master_ceiling.ceiling_max_daily_drawdown_usd || 500));
    const ddPct = Math.min(100, Math.max(2, (ddVal / ddCap) * 100));
    document.getElementById('kpi-dd').textContent = `$${fmtNum(ddVal, 2)}`;
    document.getElementById('kpi-dd-cap').textContent = `每日最高亏损停机红线: $${fmtNum(ddCap, 0)}`;
    const barDd = document.getElementById('bar-drawdown');
    const tagDd = document.getElementById('tag-dd-safe');
    if (barDd) {
        barDd.style.width = `${ddPct.toFixed(1)}%`;
        barDd.className = `progress-fill ${ddPct < 50 ? 'green' : (ddPct < 80 ? 'amber' : 'red')}`;
    }
    if (tagDd) {
        tagDd.textContent = ddPct < 50 ? '水位安全' : (ddPct < 80 ? '接近警戒' : '濒临停机');
        tagDd.className = `tag ${ddPct < 50 ? 'tag-positive' : (ddPct < 80 ? 'tag-warning' : 'tag-negative')}`;
    }

    renderPnlSvg(s.pnl_curve);
    renderDeskInstances(s.instances);
    renderOpportunities(s.recent_opportunities, st.opportunities_detected);
    renderWsShards(s.subscriptions);
    renderBooksAndFunding(s.books, s.funding);
    renderPositions(s.positions);
    renderOmsAndTriangles(s.dust, s.discovered_triangles, s.recent_executions);
    renderWaterfallAndDecay(s.waterfall, s.alpha_decay);
    renderShieldsAndAlerts(rk, s.alerts);

    // Admin views live sync
    renderAccountsTable(s.accounts);
    renderRulesTable(s.rules);
    renderSubscriptionTopics(s.subscriptions);
    renderAdminInstances(s.instances);
    renderTreasuryView(s.treasury);
}

function renderPnlSvg(curve) {
    if (!curve || curve.length === 0) return;
    document.getElementById('chart-meta').textContent = `${curve.length} 个采样点`;
    const vals = curve.map(p => Number(p.cumulative_pnl_usd));
    const minV = Math.min(0, ...vals);
    const maxV = Math.max(0.05, ...vals);
    const rangeMeta = document.getElementById('chart-range-meta');
    if (rangeMeta) {
        rangeMeta.textContent = `区间: $${fmtNum(minV, 2)} ~ +$${fmtNum(maxV, 2)}`;
    }
    const span = (maxV - minV) || 1;
    const W = 640, H = 165;
    const pts = vals.map((v, idx) => {
        const x = curve.length === 1 ? W : (idx / (curve.length - 1)) * W;
        const y = H - ((v - minV) / span) * (H - 22) - 10;
        return `${x.toFixed(1)},${y.toFixed(1)}`;
    });
    document.getElementById('pnl-line').setAttribute('d', `M ${pts.join(' L ')}`);
    document.getElementById('pnl-area').setAttribute('d', `M 0,${H} L ${pts.join(' L ')} L ${W},${H} Z`);
}

function renderDeskInstances(instances) {
    const tb = document.getElementById('desk-instances-tbody');
    if (!tb) return;
    tb.innerHTML = instances.map(i => {
        const stCls = i.stage === 'production_live' ? 'tag-positive' : (i.stage === 'shadow_paper' ? 'tag-cyan' : 'tag-warning');
        const pnl = Number(i.realized_pnl_usd);
        const safeName = localizeName(i.name).replace(/'/g, '');
        return `<tr>
            <td>
                <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;">
                    <strong>${localizeName(i.name)}</strong>
                    <button class="tip-pill-btn" onclick="openStrategyGuideModal('${i.archetype}', '${safeName}')">ⓘ 原理</button>
                </div>
                <div class="muted">${DEPTH_LABELS[i.depth_tier] || i.depth_tier} · ${i.symbols.join(', ')}</div>
            </td>
            <td><span class="tag ${stCls}">${STAGE_LABELS[i.stage] || i.stage}</span></td>
            <td class="num">${i.trades_count} / ${i.shadow_signals_count}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}"><strong>${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</strong></td>
        </tr>`;
    }).join('');
}

function renderOpportunities(opps, total) {
    const metaEl = document.getElementById('opps-meta');
    if (metaEl) metaEl.textContent = `累计捕捉 ${total} 次净赚钱机会`;
    const ovMeta = document.getElementById('opps-overview-meta');
    if (ovMeta) ovMeta.textContent = `累计捕捉 ${total} 次净赚钱信号（已扣双边手续费与深度滑点）`;

    // Overview compact preview (top 6)
    const previewTb = document.getElementById('opps-preview-tbody');
    if (previewTb) {
        previewTb.innerHTML = opps.length ? opps.slice(0, 6).map(o => `<tr>
            <td class="mono muted">${fmtTime(o.detected_at_ms)}</td>
            <td><span class="tag ${strategyTagClass(o.strategy)}">${localizeStrategyLabel(o.strategy)}</span></td>
            <td class="mono">${localizeTradeSummary(o.summary)}</td>
            <td class="num">${bpsToPctText(o.gross_edge_bps)}</td>
            <td class="num pos"><strong>+${bpsToPctText(o.net_edge_bps)}</strong></td>
            <td class="num">$${fmtNum(o.notional_usd, 2)}</td>
            <td class="num pos"><strong>+$${fmtNum(o.expected_profit_usd, 4)}</strong></td>
        </tr>`).join('') : `<tr><td colspan="7" class="muted">正在实时扫描各交易所盘口差价与永续合约资金费率...</td></tr>`;
    }

    // Dedicated filterable opportunities page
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
        tb.innerHTML = `<tr><td colspan="8" class="muted">当前筛选条件下暂无套利信号，可切换筛选标签或点击右上角「模拟触发一条差价信号」。</td></tr>`;
        return;
    }
    tb.innerHTML = filtered.slice(0, 30).map(o => `<tr>
        <td class="mono muted">${fmtTime(o.detected_at_ms)}</td>
        <td><span class="tag ${strategyTagClass(o.strategy)}">${localizeStrategyLabel(o.strategy)}</span></td>
        <td class="mono">${localizeTradeSummary(o.summary)}</td>
        <td class="num">${bpsToPctText(o.gross_edge_bps)}</td>
        <td class="num muted">${o.estimated_fees_bps} bps</td>
        <td class="num pos"><strong>+${bpsToPctText(o.net_edge_bps)}</strong></td>
        <td class="num">$${fmtNum(o.notional_usd, 2)}</td>
        <td class="num pos"><strong>+$${fmtNum(o.expected_profit_usd, 4)}</strong></td>
    </tr>`).join('');
}

function renderWsShards(sub) {
    const kAct = document.getElementById('ws-kpi-active');
    const kPru = document.getElementById('ws-kpi-pruned');
    const kSav = document.getElementById('ws-kpi-saved');
    const barSav = document.getElementById('bar-ws-saved');
    if (kAct) kAct.textContent = `${sub.active_topics_count} 个频道`;
    if (kPru) kPru.textContent = `${sub.pruned_idle_topics_count} 个频道`;
    if (kSav) kSav.textContent = `${sub.bandwidth_saved_pct}%`;
    if (barSav) barSav.style.width = `${Math.min(100, Number(sub.bandwidth_saved_pct || 0))}%`;

    const meta = document.getElementById('ws-gov-meta');
    if (meta) {
        meta.textContent = `共运行 ${sub.shards.length} 个 WebSocket 连接分片 · 自动限制单连接流数防断线`;
    }

    const tb = document.getElementById('ws-shards-tbody');
    if (!tb) return;
    tb.innerHTML = sub.shards.map(sh => {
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
    }).join('');
}

function renderBooksAndFunding(books, funding) {
    const sortedFunding = [...funding].sort((a, b) => Number(b.funding_rate) - Number(a.funding_rate));
    document.getElementById('funding-tbody').innerHTML = sortedFunding.map(f => {
        const bps = (Number(f.funding_rate) * 10000).toFixed(2);
        const apr = (Number(f.funding_rate) * 3 * 365 * 100).toFixed(1);
        return `<tr>
            <td class="mono"><strong>${f.symbol}</strong></td>
            <td><span class="tag">${f.exchange.toUpperCase()}</span></td>
            <td class="num ${bps >= 0 ? 'pos' : 'neg'}">${bps >= 0 ? '+' : ''}${bps} bps</td>
            <td class="num ${apr >= 25 ? 'pos' : ''}"><strong>${apr}%</strong> ${apr >= 25 ? '<span class="tag tag-positive">高息推荐</span>' : ''}</td>
            <td class="num">$${fmtNum(f.mark_price, 2)}</td>
            <td><span class="tag ${f.source === 'live_ws' ? 'tag-positive' : ''}">${f.source === 'live_ws' ? '实盘WS' : '模拟行情'}</span></td>
        </tr>`;
    }).join('');

    const q = (document.getElementById('filter-book-sym')?.value || '').trim().toUpperCase();
    const filteredBooks = books.filter(b => {
        const instOk = bookFilterType === 'all' || b.instrument === bookFilterType;
        const symOk = !q || b.symbol.toUpperCase().includes(q) || b.exchange.toUpperCase().includes(q);
        return instOk && symOk;
    });

    document.getElementById('books-tbody').innerHTML = filteredBooks.slice(0, 32).map(b => {
        const bid = b.bids[0]?.price || 0;
        const ask = b.asks[0]?.price || 0;
        const spreadBps = bid > 0 ? (((ask - bid) / bid) * 10000).toFixed(2) : '0.00';
        const bidDepth = b.bids.reduce((acc, l) => acc + Number(l.price) * Number(l.quantity), 0);
        const askDepth = b.asks.reduce((acc, l) => acc + Number(l.price) * Number(l.quantity), 0);
        return `<tr>
            <td class="mono"><strong>${b.symbol}</strong></td>
            <td><span class="tag ${b.instrument === 'spot' ? 'tag-cyan' : ''}">${b.instrument === 'spot' ? '现货' : '永续合约'}</span></td>
            <td><strong>${b.exchange.toUpperCase()}</strong></td>
            <td class="num pos">${bid}</td>
            <td class="num neg">${ask}</td>
            <td class="num">${spreadBps} bps</td>
            <td class="num muted">$${fmtNum(bidDepth, 0)}</td>
            <td class="num muted">$${fmtNum(askDepth, 0)}</td>
            <td><span class="tag ${b.source === 'live_ws' ? 'tag-positive' : ''}">${b.source === 'live_ws' ? '实盘WS' : '模拟行情'}</span></td>
        </tr>`;
    }).join('') || `<tr><td colspan="9" class="muted">没有匹配的盘口数据</td></tr>`;
}

function renderPositions(positions) {
    const tb = document.getElementById('positions-tbody');
    if (!positions.length) {
        tb.innerHTML = `<tr><td colspan="11" class="muted">当前暂无持仓中的期现对冲仓位；可点击右上角「模拟新建一笔期现仓位」体验收息与风控监控。</td></tr>`;
        return;
    }
    tb.innerHTML = positions.map(p => {
        const dist = Number(p.distance_to_liq_pct);
        const distCls = dist < 18 ? 'neg' : (dist < 25 ? 'warn-text' : 'pos');
        const barCls = dist < 18 ? 'red' : (dist < 25 ? 'amber' : 'green');
        const pnl = Number(p.net_pnl_usd);
        return `<tr>
            <td class="mono"><strong>${p.exchange.toUpperCase()} · ${p.symbol}</strong><div class="muted">每 ${p.funding_interval_hours} 小时结算收息</div></td>
            <td><span class="tag ${p.status === 'open' ? 'tag-positive' : ''}">${p.status === 'open' ? '持仓收息中' : '已平仓'}</span></td>
            <td class="num">${p.base_qty} ($${fmtNum(p.notional_usd, 0)})</td>
            <td class="num">${p.leverage}倍 / ${p.margin_ratio_pct}%</td>
            <td style="min-width:125px;">
                <div class="mono ${distCls}"><strong>${p.distance_to_liq_pct}%</strong></div>
                <div class="progress-track"><div class="progress-fill ${barCls}" style="width:${Math.min(100, dist * 2)}%;"></div></div>
            </td>
            <td>${renderAdlLights(p.adl_lights || 2)}</td>
            <td class="num">${p.breakeven_days} 天</td>
            <td class="num pos"><strong>${p.current_apr_pct}%</strong></td>
            <td class="num pos">+$${fmtNum(p.accrued_funding_usd, 4)}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}"><strong>${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</strong></td>
            <td>${p.status === 'open' ? `<button class="btn btn-xs btn-danger" onclick="closePosition('${p.id}')">双边平仓</button>` : '<span class="muted">已结束</span>'}</td>
        </tr>`;
    }).join('');
}

function renderOmsAndTriangles(dust, triangles, execs) {
    const dtb = document.getElementById('dust-tbody');
    dtb.innerHTML = dust.length ? dust.map(d => `<tr>
        <td><strong>${d.exchange.toUpperCase()}</strong></td>
        <td class="mono">${d.asset}</td>
        <td class="num">${d.dust_qty}</td>
        <td class="num">$${d.estimated_usd}</td>
        <td><span class="tag ${d.sweepable ? 'tag-positive' : ''}">${d.sweepable ? '满$5可换回USDT' : '未满$5累计中'}</span></td>
    </tr>`).join('') : `<tr><td colspan="5" class="muted">账户干净，当前没有零散碎币残余</td></tr>`;

    document.getElementById('triangles-tbody').innerHTML = triangles.map(t => `<tr>
        <td class="mono cyan-text"><strong>${t.name}</strong></td>
        <td><span class="tag">${t.quote_asset}</span></td>
        <td class="mono">${t.leg1_symbol}</td>
        <td class="mono">${t.leg2_symbol}</td>
        <td class="mono">${t.leg3_symbol}</td>
    </tr>`).join('');

    const filteredExecs = execs.filter(e => execFilterType === 'all' || e.status === execFilterType);
    document.getElementById('execs-tbody').innerHTML = filteredExecs.length ? filteredExecs.slice(0, 30).map(e => {
        const pnl = Number(e.realized_pnl_usd);
        const stCls = e.status === 'filled' ? 'tag-positive' : 'tag-warning';
        const stText = e.status === 'filled' ? '双边成功' : '单边失败已自动平仓';
        return `<tr>
            <td class="mono muted">${fmtTime(e.timestamp_ms)}</td>
            <td><span class="tag ${strategyTagClass(e.strategy)}">${localizeStrategyLabel(e.strategy)}</span></td>
            <td><span class="tag ${stCls}">${stText}</span></td>
            <td class="mono">${localizeTradeSummary(e.summary)}</td>
            <td class="num">$${fmtNum(e.notional_usd, 2)}</td>
            <td class="num muted">$${fmtNum(e.total_fees_usd, 4)}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}"><strong>${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</strong></td>
            <td class="num muted">${e.total_latency_us} 微秒</td>
        </tr>`;
    }).join('') : `<tr><td colspan="8" class="muted">当前筛选状态下暂无成交记录</td></tr>`;
}

function renderWaterfallAndDecay(wf, decay) {
    const netVal = Number(wf.net_realized_pnl_usd || 0);
    const netBanner = document.getElementById('wf-net-banner');
    if (netBanner) {
        netBanner.textContent = `最终落袋净利润: ${netVal >= 0 ? '+' : ''}$${fmtNum(netVal, 4)}`;
        netBanner.className = `tag ${netVal >= 0 ? 'tag-positive' : 'tag-negative'}`;
    }

    const incomes = [
        { label: '➕ 跨所搬砖与三角毛差价收入', val: Number(wf.gross_spread_usd || 0) },
        { label: '➕ 永续合约资金费利息收入', val: Number(wf.funding_income_usd || 0) },
        { label: '➕ 挂单做市负费率返佣收入', val: Number(wf.maker_rebates_usd || 0) },
        { label: '➕ 期现基差回归贡献', val: Number(wf.basis_convergence_usd || 0) }
    ];
    const costs = [
        { label: '➖ 交易所吃单手续费支出', val: Math.abs(Number(wf.taker_fees_usd || 0)) },
        { label: '➖ 盘口深度滑点损耗', val: Math.abs(Number(wf.slippage_cost_usd || 0)) },
        { label: '➖ 单边失败应急平仓磨损', val: Math.abs(Number(wf.rollback_friction_usd || 0)) }
    ];
    const maxScale = Math.max(0.01, ...incomes.map(i => Math.abs(i.val)), ...costs.map(c => c.val));

    const incCol = document.getElementById('wf-income-col');
    if (incCol) {
        incCol.innerHTML = incomes.map(it => {
            const pct = Math.min(100, Math.round((Math.abs(it.val) / maxScale) * 100));
            return `<div class="wf-bar-row">
                <div class="wf-bar-top">
                    <span class="kpi-label">${it.label}</span>
                    <strong class="mono pos">+${fmtNum(it.val, 4)} USD</strong>
                </div>
                <div class="progress-track"><div class="progress-fill green" style="width:${pct}%;"></div></div>
            </div>`;
        }).join('');
    }

    const costCol = document.getElementById('wf-cost-col');
    if (costCol) {
        costCol.innerHTML = costs.map(it => {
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
                <span class="kpi-label"><strong>〓 扣除全部成本后最终落袋净赚</strong></span>
                <strong class="mono ${netVal >= 0 ? 'pos' : 'neg'}" style="font-size:16px;">${netVal >= 0 ? '+' : ''}$${fmtNum(netVal, 4)}</strong>
            </div>
        </div>`;
    }

    const rows = [];
    Object.entries(wf.by_strategy || {}).forEach(([k, v]) => rows.push(['按套利策略', localizeStrategyLabel(k), v]));
    Object.entries(wf.by_symbol || {}).forEach(([k, v]) => rows.push(['按交易币对', k, v]));
    Object.entries(wf.by_exchange || {}).forEach(([k, v]) => rows.push(['按交易所', k.toUpperCase(), v]));
    const filteredRows = rows.filter(r => attrDimFilter === 'all' || r[0] === attrDimFilter);

    document.getElementById('attribution-tbody').innerHTML = filteredRows.length ? filteredRows.map(([dim, name, v]) => {
        const n = Number(v);
        return `<tr><td><span class="tag">${dim}</span></td><td class="mono"><strong>${name}</strong></td><td class="num ${n >= 0 ? 'pos' : 'neg'}"><strong>${n >= 0 ? '+' : ''}$${fmtNum(n, 4)}</strong></td></tr>`;
    }).join('') : `<tr><td colspan="3" class="muted">等待成交后自动生成多维收益贡献榜...</td></tr>`;

    document.getElementById('decay-tbody').innerHTML = (decay.recent_samples || []).map(s => `<tr>
        <td class="mono"><strong>${s.route_key}</strong></td>
        <td class="num pos">+${s.initial_net_edge_bps} bps</td>
        <td class="num">${s.edge_after_50ms_bps} bps</td>
        <td class="num muted">${s.edge_after_150ms_bps} bps</td>
        <td><span class="tag ${s.survived_50ms ? 'tag-positive' : 'tag-negative'}">${s.survived_50ms ? '来得及吃单' : '差价已消失'}</span></td>
    </tr>`).join('') || `<tr><td colspan="5" class="muted">触发信号后系统会自动实测 50 毫秒与 150 毫秒后的残余利润...</td></tr>`;
}

function renderShieldsAndAlerts(rk, alerts) {
    const shields = [
        {
            title: '1. 防暂停充提假差价保护',
            status: '实时保护中',
            cls: 'tag-positive',
            desc: `当跨所差价异常超过 ${(rk.master_ceiling.max_rational_spread_bps / 100).toFixed(2)}% (${rk.master_ceiling.max_rational_spread_bps} bps) 或检测到充提维护时自动拒单，防低买后提不出币。`
        },
        {
            title: '2. 防稳定币暴跌脱锚保护',
            status: rk.stablecoin_peg_healthy ? '锚定正常' : '已停机保护',
            cls: rk.stablecoin_peg_healthy ? 'tag-positive' : 'tag-negative',
            desc: `实时监控 USDC (${rk.usdc_usdt_peg}) 与 FDUSD (${rk.fdusd_usdt_peg})，偏离 $1.00 超过 ${(rk.master_ceiling.max_stablecoin_depeg_bps / 100).toFixed(2)}% 立即熔断。`
        },
        {
            title: '3. 单交易所故障独立隔离',
            status: (rk.isolated_venues || []).length ? `已隔离: ${rk.isolated_venues.join(',')}` : '三所全部健康',
            cls: (rk.isolated_venues || []).length ? 'tag-warning' : 'tag-positive',
            desc: '某一家交易所接口卡顿或维护时，仅临时隔离该交易所，其余两家正常交易所继续运行套利。'
        }
    ];
    document.getElementById('shields-grid').innerHTML = shields.map(sh => `<div class="step-card">
        <div style="display:flex;justify-content:space-between;align-items:center;">
            <strong>${sh.title}</strong>
            <span class="tag ${sh.cls}">${sh.status}</span>
        </div>
        <span class="muted">${sh.desc}</span>
    </div>`).join('');

    document.getElementById('risk-rejects-tbody').innerHTML = (rk.recent_rejections || []).slice(0, 15).map(r => `<tr>
        <td class="mono muted">${fmtTime(r.timestamp_ms)}</td>
        <td><span class="tag ${strategyTagClass(r.strategy)}">${localizeStrategyLabel(r.strategy)}</span></td>
        <td class="mono">${r.route_key}</td>
        <td class="neg">${r.reason}</td>
    </tr>`).join('') || `<tr><td colspan="4" class="muted">当前运行平稳，没有被风控拦截的异常订单</td></tr>`;

    document.getElementById('alerts-tbody').innerHTML = (alerts || []).slice(0, 15).map(a => `<tr>
        <td class="mono muted">${fmtTime(a.timestamp_ms)}</td>
        <td><span class="tag ${a.severity === 'critical' ? 'tag-negative' : (a.severity === 'warning' ? 'tag-warning' : 'tag-cyan')}">${localizeSeverity(a.severity)}</span></td>
        <td><strong>${a.title}</strong></td>
        <td class="muted">${a.message}</td>
    </tr>`).join('') || `<tr><td colspan="4" class="muted">暂无告警通知</td></tr>`;
}

// ================= TRADITIONAL ENTERPRISE ADMIN RENDERERS =================

function renderAccountsTable(accounts) {
    const filterEx = document.getElementById('filter-acc-ex')?.value || 'all';
    const filtered = accounts.filter(a => filterEx === 'all' || a.exchange === filterEx);
    const envNames = { local_paper: '本地模拟盘', exchange_testnet: '官方测试网', mainnet: '正式实盘' };

    document.getElementById('accounts-tbody').innerHTML = filtered.map(a => `<tr>
        <td class="mono"><strong>${a.account_id}</strong></td>
        <td><strong>${localizeName(a.label)}</strong> <span class="tag tag-cyan">${a.exchange.toUpperCase()}</span></td>
        <td><span class="tag ${a.environment === 'mainnet' ? 'tag-warning' : 'tag-positive'}">${envNames[a.environment] || a.environment}</span></td>
        <td>${a.margin_mode === 'unified_trading_account' ? '<span class="tag tag-cyan">统一账户 UTA</span>' : '<span class="tag">普通分仓</span>'}</td>
        <td>${a.vip_tier} · ${a.platform_token_fee_discount ? '<span class="pos">平台币抵扣</span>' : '<span class="warn-text">扣币自动多买补齐</span>'}</td>
        <td class="num">${a.spot_maker_bps} / ${a.spot_taker_bps} bps</td>
        <td class="num">${a.perp_taker_bps} bps</td>
        <td class="mono muted">${a.last_health_status}</td>
        <td>
            <div style="display:flex;gap:6px;">
                <button class="btn btn-xs" onclick="openAccountModal('${a.account_id}')">编辑</button>
                <button class="btn btn-xs" onclick="diagnoseAccount('${a.account_id}')">测速校准</button>
            </div>
        </td>
    </tr>`).join('');
}

function renderRulesTable(rules) {
    const kw = (document.getElementById('search-rules')?.value || '').trim().toUpperCase();
    const st = document.getElementById('filter-rules-status')?.value || 'all';

    const filtered = rules.filter(r => {
        if (kw && !r.symbol.includes(kw)) return false;
        if (st === 'enabled' && !r.enabled) return false;
        if (st === 'disabled' && r.enabled) return false;
        return true;
    });

    document.getElementById('rules-tbody').innerHTML = filtered.map(r => {
        const depthTxt = DEPTH_LABELS[r.depth_tier_override] || '跟随全局默认';
        const spreadTxt = r.min_net_spread_bps_override != null
            ? `${r.min_net_spread_bps_override} bps (${(Number(r.min_net_spread_bps_override) / 100).toFixed(2)}%)`
            : '跟随策略默认';
        return `<tr>
            <td class="mono" style="font-size:13.5px;"><strong>${r.symbol}</strong></td>
            <td>
                <button class="switch-btn" onclick="quickToggleRule('${r.symbol}', ${!r.enabled})">
                    <span class="switch-track ${r.enabled ? 'on' : ''}"><span class="switch-thumb"></span></span>
                    <span>${r.enabled ? '已启用' : '已停用'}</span>
                </button>
            </td>
            <td><span class="tag">${r.category_tag === 'MAJOR' ? '主流币' : (r.category_tag === 'ALTCOIN' ? '山寨币' : '交叉盘')}</span></td>
            <td>${r.spot_account_ids.map(id => `<span class="tag tag-cyan" style="margin:1px;">${id}</span>`).join(' ')}</td>
            <td>${(r.perp_account_ids || []).length ? r.perp_account_ids.map(id => `<span class="tag" style="margin:1px;">${id}</span>`).join(' ') : '<span class="muted">不跑合约</span>'}</td>
            <td><span class="tag">${depthTxt}</span></td>
            <td class="num">${spreadTxt}</td>
            <td class="num">${r.max_order_usd_override ? '$' + r.max_order_usd_override : '默认'}</td>
            <td>${(r.blocked_directions || []).length ? `<span class="neg mono">${r.blocked_directions.join(', ')}</span>` : '<span class="muted">双向允许</span>'}</td>
            <td>
                <div style="display:flex;gap:6px;">
                    <button class="btn btn-xs btn-admin" onclick="openRuleModal('${r.symbol}')">编辑</button>
                    <button class="btn btn-xs btn-danger" onclick="deleteRule('${r.symbol}')">删除</button>
                </div>
            </td>
        </tr>`;
    }).join('');
}

function selectDepthCard(tier) {
    document.getElementById('sub-tier').value = tier;
    document.querySelectorAll('.depth-option').forEach(el => {
        el.classList.toggle('selected', el.getAttribute('data-tier') === tier);
    });
}

function renderSubscriptionTopics(sub) {
    if (sub?.config?.default_depth_tier) {
        selectDepthCard(sub.config.default_depth_tier);
    }
    document.getElementById('sub-topics-tbody').innerHTML = (sub.active_topics || []).map(t => `<tr>
        <td><strong>${t.exchange.toUpperCase()}</strong></td>
        <td class="mono"><strong>${t.symbol}</strong></td>
        <td><span class="tag">${t.instrument === 'spot' ? '现货' : '永续合约'}</span></td>
        <td><span class="tag tag-cyan">${DEPTH_LABELS[t.depth_tier] || t.depth_tier}</span></td>
        <td class="mono pos">${t.native_channel}</td>
    </tr>`).join('');
}

function renderAdminInstances(instances) {
    document.getElementById('adm-instances-tbody').innerHTML = instances.map(i => {
        const nextStage = i.stage === 'shadow_paper' ? 'canary_live' : (i.stage === 'canary_live' ? 'production_live' : 'shadow_paper');
        const btnTxt = i.stage === 'shadow_paper' ? '升级为小额实盘' : (i.stage === 'canary_live' ? '升级为正式运行' : '切回模拟试跑');
        const stCls = i.stage === 'production_live' ? 'tag-positive' : (i.stage === 'shadow_paper' ? 'tag-cyan' : 'tag-warning');
        const g = STRATEGY_GUIDES[i.archetype] || STRATEGY_GUIDES.spatial_taker_taker;
        const safeName = localizeName(i.name).replace(/'/g, '');
        return `<tr>
            <td><strong>${localizeName(i.name)}</strong><div class="mono muted">${i.instance_id}</div></td>
            <td style="max-width:300px;">
                <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;margin-bottom:3px;">
                    <strong>${ARCH_LABELS[i.archetype] || i.archetype}</strong>
                    <button class="tip-pill-btn" onclick="openStrategyGuideModal('${i.archetype}', '${safeName}')">ⓘ 策略详解</button>
                </div>
                <div class="muted" style="font-size:12px;line-height:1.45;">${g.shortTip}</div>
            </td>
            <td><span class="tag ${stCls}">${STAGE_LABELS[i.stage] || i.stage}</span></td>
            <td class="mono">${i.symbols.join(', ')}</td>
            <td><span class="tag">${DEPTH_LABELS[i.depth_tier] || i.depth_tier}</span></td>
            <td class="num">$${i.order_notional_usd}</td>
            <td class="num pos">${i.alpha_decay_50ms_survival_pct}%</td>
            <td class="num">$${fmtNum(i.realized_pnl_usd, 4)}</td>
            <td>
                <div style="display:flex;gap:6px;">
                    <button class="btn btn-xs" onclick="openInstanceModal('${i.instance_id}')">编辑参数</button>
                    <button class="btn btn-xs btn-admin" onclick="promoteInstance('${i.instance_id}', '${nextStage}')">${btnTxt}</button>
                </div>
            </td>
        </tr>`;
    }).join('');
}

function renderTreasuryView(tr) {
    const mh = tr.macro_hedge;
    document.getElementById('macro-hedge-tbody').innerHTML = (mh.rows || []).map(r => `<tr>
        <td class="mono"><strong>${r.asset}</strong></td>
        <td class="num">${r.total_spot_inventory}</td>
        <td class="num cyan-text">${r.macro_perp_short_qty}</td>
        <td class="num ${Number(r.unhedged_beta_usd) > 100 ? 'warn-text' : 'pos'}">$${fmtNum(r.unhedged_beta_usd, 2)}</td>
        <td class="num pos">${r.coverage_pct}%</td>
    </tr>`).join('');

    document.getElementById('transfers-tbody').innerHTML = (tr.in_flight_transfers || []).map(t => `<tr>
        <td class="mono muted">${String(t.transfer_id).slice(0, 8)}</td>
        <td><strong>${t.asset}</strong> · <span class="tag tag-cyan">${t.chain}</span></td>
        <td>${t.from_exchange.toUpperCase()} → ${t.to_exchange.toUpperCase()}</td>
        <td class="num">${t.amount}</td>
        <td class="num muted">${t.chain_fee}</td>
        <td class="num pos">${t.net_arrival_amount} ($${fmtNum(t.usd_value, 2)})</td>
        <td><span class="tag ${t.status === 'in_flight' ? 'tag-warning' : 'tag-positive'}">${t.status === 'in_flight' ? '区块链确认在途中(净值受保护)' : '已确认到账'}</span></td>
        <td>${t.status === 'in_flight' ? `<button class="btn btn-xs btn-success" onclick="settleTransfer('${t.transfer_id}')">确认已到账</button>` : '<span class="muted">已完成</span>'}</td>
    </tr>`).join('') || `<tr><td colspan="8" class="muted">暂无跨所提币划转记录</td></tr>`;
}

function renderCatalogTable() {
    const kw = (document.getElementById('search-catalog')?.value || '').trim().toUpperCase();
    const rows = catalogSpecsCache.filter(s => !kw || s.symbol.includes(kw));
    document.getElementById('catalog-tbody').innerHTML = rows.slice(0, 40).map(s => {
        const healthy = s.deposit_enabled && s.withdraw_enabled;
        return `<tr>
            <td class="mono"><strong>${s.symbol}</strong></td>
            <td>${s.exchange.toUpperCase()}</td>
            <td><span class="tag">${s.instrument === 'spot' ? '现货' : '永续合约'}</span></td>
            <td class="num">${s.price_tick}</td>
            <td class="num">${s.qty_step}</td>
            <td class="num cyan-text">${s.contract_multiplier}</td>
            <td class="num">$${s.min_notional_usd}</td>
            <td class="num">${s.instrument === 'perp' ? s.funding_interval_hours + ' 小时' : '--'}</td>
            <td><span class="tag ${healthy ? 'tag-positive' : 'tag-negative'}">${healthy ? '充提正常' : '充提维护暂停'}</span></td>
            <td><button class="btn btn-xs" onclick="toggleWalletHealth('${s.exchange}', '${s.symbol}', ${!healthy})">${healthy ? '标记充提暂停' : '恢复充提正常'}</button></td>
        </tr>`;
    }).join('');
}

async function refreshAdminExtras() {
    try {
        const [catRes, instRes, verRes, usrRes, audRes, cfgRes] = await Promise.all([
            apiFetch('/api/admin/catalog'),
            apiFetch('/api/admin/instances'),
            apiFetch('/api/admin/config/versions'),
            apiFetch('/api/admin/users'),
            apiFetch('/api/admin/audit-logs'),
            apiFetch('/api/admin/config')
        ]);

        catalogSpecsCache = catRes.specs || [];
        renderCatalogTable();

        if (cfgRes.config?.alerts) {
            const al = cfgRes.config.alerts;
            document.getElementById('al-feishu').value = al.feishu_webhook_url || '';
            document.getElementById('al-slack').value = al.slack_webhook_url || '';
            document.getElementById('al-tg-tok').value = al.telegram_bot_token || '';
            document.getElementById('al-tg-chat').value = al.telegram_chat_id || '';
            document.getElementById('al-on-rb').checked = al.notify_on_rollback;
            document.getElementById('al-on-cb').checked = al.notify_on_circuit_breaker;
            document.getElementById('al-on-sk').checked = al.notify_on_skew;
        }

        presetsCache = instRes.presets || [];
        document.getElementById('presets-grid').innerHTML = presetsCache.map(p => `<div class="step-card">
            <div>
                <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap;margin-bottom:6px;">
                    <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;">
                        <strong style="font-size:14px;">${currentLang === 'en' ? p.title_en : p.title_zh}</strong>
                        <button class="tip-pill-btn" onclick="openStrategyGuideModal('${p.archetype}', '${(currentLang === 'en' ? p.title_en : p.title_zh).replace(/'/g, '')}')">ⓘ 策略详解</button>
                    </div>
                    <span class="tag tag-cyan">${DEPTH_LABELS[p.recommended_depth] || p.recommended_depth}</span>
                </div>
                <div class="muted">${currentLang === 'en' ? p.description_en : p.description_zh}</div>
            </div>
            <div style="display:flex;justify-content:space-between;align-items:center;">
                <span class="muted">最低净利: ${p.min_net_spread_bps} bps · 默认单笔: $${p.default_notional_usd}</span>
                <button class="btn btn-xs btn-admin" onclick="instantiatePreset('${p.template_id}')">一键添加并试跑</button>
            </div>
        </div>`).join('');

        document.getElementById('versions-tbody').innerHTML = (verRes.versions || []).map(v => `<tr>
            <td class="mono cyan-text"><strong>v${v.version}</strong></td>
            <td class="mono muted">${fmtTime(v.timestamp_ms)}</td>
            <td class="mono">${v.actor}</td>
            <td>${v.note}</td>
            <td><button class="btn btn-xs btn-admin" onclick="rollbackConfig(${v.version})">恢复此版本</button></td>
        </tr>`).join('');

        const roleNames = {
            super_admin: '超级管理员 (全部权限)',
            risk_officer: '风控总监',
            quant_operator: '交易操作员',
            viewer: '只读观察员'
        };
        document.getElementById('users-tbody').innerHTML = (usrRes.users || []).map(u => `<tr>
            <td class="mono"><strong>${u.username}</strong></td>
            <td>${u.display_name}</td>
            <td><span class="tag tag-cyan">${roleNames[u.role] || u.role}</span></td>
            <td><span class="tag tag-positive">${u.enabled ? '正常启用' : '已禁用'}</span></td>
        </tr>`).join('');

        document.getElementById('audit-tbody').innerHTML = (audRes.entries || []).slice(0, 25).map(e => `<tr>
            <td class="mono muted">${fmtTime(e.timestamp_ms)}</td>
            <td class="mono">${e.actor}</td>
            <td class="mono cyan-text">v${e.config_version}</td>
            <td><span class="tag">${e.category}</span></td>
            <td class="mono">${e.action}</td>
            <td>${e.summary}</td>
        </tr>`).join('');
    } catch (err) {
        console.warn('Admin refresh:', err.message);
    }
}

// ================= MODAL EDITORS (ZERO RAW ID TYPING) =================

function updateSpreadHelper() {
    const bps = Number(document.getElementById('rule-spread').value || 0);
    const pct = (bps / 100).toFixed(3);
    const usdPer1k = (1000 * bps / 10000).toFixed(2);
    document.getElementById('rule-spread-helper').textContent =
        `约合 ${pct}% 净利润（扣除双边手续费后，每交易 $1,000 至少净赚 $${usdPer1k} 才会下单）`;
}

function openRuleModal(symbolOrNull) {
    const accounts = latestState?.accounts || [];
    const existing = symbolOrNull ? (latestState?.rules || []).find(r => r.symbol === symbolOrNull) : null;

    document.getElementById('modal-rule-title').textContent = existing ? `编辑套利币对：${existing.symbol}` : '新增套利币对规则';
    document.getElementById('rule-sym').value = existing ? existing.symbol : 'BNB/USDT';
    document.getElementById('rule-cat').value = existing ? existing.category_tag : 'ALTCOIN';
    document.getElementById('rule-depth').value = existing?.depth_tier_override || 'l2_top5';
    document.getElementById('rule-enabled').value = existing ? String(existing.enabled) : 'true';
    document.getElementById('rule-spread').value = existing?.min_net_spread_bps_override ?? '5.0';
    document.getElementById('rule-maxusd').value = existing?.max_order_usd_override ?? '1500';
    updateSpreadHelper();

    const selSpot = new Set(existing ? existing.spot_account_ids : accounts.map(a => a.account_id));
    const selPerp = new Set(existing ? existing.perp_account_ids : []);

    document.getElementById('rule-spot-checkboxes').innerHTML = accounts.map(a => `
        <label class="check-pill">
            <input type="checkbox" name="rule-spot-acc" value="${a.account_id}" ${selSpot.has(a.account_id) ? 'checked' : ''} />
            <span>${localizeName(a.label)} (${a.exchange.toUpperCase()})</span>
        </label>
    `).join('');

    document.getElementById('rule-perp-checkboxes').innerHTML = accounts.map(a => `
        <label class="check-pill">
            <input type="checkbox" name="rule-perp-acc" value="${a.account_id}" ${selPerp.has(a.account_id) ? 'checked' : ''} />
            <span>${localizeName(a.label)} (${a.exchange.toUpperCase()})</span>
        </label>
    `).join('');

    const blockedSet = new Set(existing?.blocked_directions || []);
    document.querySelectorAll('#rule-blocked-checkboxes input[type="checkbox"]').forEach(cb => {
        cb.checked = blockedSet.has(cb.value);
    });

    openModal('modal-rule');
}

async function saveRoutingRule() {
    try {
        const spotAccs = Array.from(document.querySelectorAll('input[name="rule-spot-acc"]:checked')).map(el => el.value);
        const perpAccs = Array.from(document.querySelectorAll('input[name="rule-perp-acc"]:checked')).map(el => el.value);
        const blocked = Array.from(document.querySelectorAll('#rule-blocked-checkboxes input[type="checkbox"]:checked')).map(el => el.value);

        const payload = {
            symbol: document.getElementById('rule-sym').value.trim().toUpperCase(),
            enabled: document.getElementById('rule-enabled').value === 'true',
            category_tag: document.getElementById('rule-cat').value,
            spot_account_ids: spotAccs,
            perp_account_ids: perpAccs,
            blocked_directions: blocked,
            depth_tier_override: document.getElementById('rule-depth').value,
            min_net_spread_bps_override: document.getElementById('rule-spread').value,
            max_order_usd_override: document.getElementById('rule-maxusd').value,
            slippage_bps_override: "1.5"
        };
        const r = await apiFetch('/api/admin/rules', { method: 'PUT', body: JSON.stringify(payload) });
        closeModal('modal-rule');
        showToast(`币对规则已保存！行情订阅自动更新：新增 ${r.topics_added} 个 / 退订 ${r.topics_removed} 个`);
    } catch (e) { showToast(e.message, true); }
}

async function deleteRule(symbol) {
    try {
        await apiFetch(`/api/admin/rules?symbol=${encodeURIComponent(symbol)}`, { method: 'DELETE' });
        showToast(`已删除 ${symbol} 规则并自动退订其行情`);
    } catch (e) { showToast(e.message, true); }
}

function openAccountModal(accountIdOrNull) {
    const existing = accountIdOrNull ? (latestState?.accounts || []).find(a => a.account_id === accountIdOrNull) : null;
    document.getElementById('modal-acc-title').textContent = existing ? `编辑账户：${localizeName(existing.label)}` : '新增交易所账户';
    document.getElementById('acc-id').value = existing ? existing.account_id : 'bn-sub-02';
    document.getElementById('acc-label').value = existing ? localizeName(existing.label) : '币安子账户 02';
    document.getElementById('acc-ex').value = existing ? existing.exchange : 'binance';
    document.getElementById('acc-env').value = existing ? existing.environment : 'local_paper';
    document.getElementById('acc-margin').value = existing ? existing.margin_mode : 'unified_trading_account';
    document.getElementById('acc-vip').value = existing ? existing.vip_tier : 'VIP1';
    document.getElementById('acc-sm').value = existing ? existing.spot_maker_bps : '6.00';
    document.getElementById('acc-st').value = existing ? existing.spot_taker_bps : '7.50';
    document.getElementById('acc-pt').value = existing ? existing.perp_taker_bps : '4.00';
    document.getElementById('acc-bnb').checked = existing ? existing.platform_token_fee_discount : true;
    document.getElementById('acc-enabled').checked = existing ? existing.enabled : true;
    document.getElementById('acc-key').value = '';
    document.getElementById('acc-sec').value = '';
    document.getElementById('acc-pass').value = '';
    openModal('modal-account');
}

async function saveAccount() {
    try {
        const payload = {
            account_id: document.getElementById('acc-id').value.trim(),
            label: document.getElementById('acc-label').value.trim(),
            exchange: document.getElementById('acc-ex').value,
            enabled: document.getElementById('acc-enabled').checked,
            environment: document.getElementById('acc-env').value,
            margin_mode: document.getElementById('acc-margin').value,
            vip_tier: document.getElementById('acc-vip').value.trim(),
            spot_maker_bps: document.getElementById('acc-sm').value,
            spot_taker_bps: document.getElementById('acc-st').value,
            perp_maker_bps: "1.50",
            perp_taker_bps: document.getElementById('acc-pt').value,
            platform_token_fee_discount: document.getElementById('acc-bnb').checked,
            max_orders_per_sec: 20,
            rest_weight_per_min: 1200,
            raw_api_key: document.getElementById('acc-key').value || null,
            raw_api_secret: document.getElementById('acc-sec').value || null,
            raw_passphrase: document.getElementById('acc-pass').value || null
        };
        const r = await apiFetch('/api/admin/accounts', { method: 'PUT', body: JSON.stringify(payload) });
        closeModal('modal-account');
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

function updateInstSpreadHint() {
    const bps = Number(document.getElementById('inst-spread')?.value || 0);
    const usd = Number(document.getElementById('inst-notional')?.value || 1000);
    const pct = (bps / 100).toFixed(3);
    const minProfit = ((usd * bps) / 10000).toFixed(2);
    const el = document.getElementById('inst-spread-hint');
    if (el) {
        el.textContent = `约合 ${pct}% 净利门槛（扣除全部手续费后，按当前单笔 $${usd} 计算，至少净赚 +$${minProfit} 才会发单）`;
    }
}

function openInstanceModal(instanceId) {
    const inst = (latestState?.instances || []).find(i => i.instance_id === instanceId);
    if (!inst) return;
    document.getElementById('inst-id').value = inst.instance_id;
    document.getElementById('inst-name').value = localizeName(inst.name);
    document.getElementById('inst-stage').value = inst.stage;
    document.getElementById('inst-notional').value = inst.order_notional_usd;
    document.getElementById('inst-spread').value = inst.min_net_spread_bps;
    document.getElementById('inst-depth').value = inst.depth_tier;
    document.getElementById('inst-enabled').value = String(inst.enabled);
    updateInstSpreadHint();

    const g = STRATEGY_GUIDES[inst.archetype] || STRATEGY_GUIDES.spatial_taker_taker;
    const safeName = localizeName(inst.name).replace(/'/g, '');
    const guideBox = document.getElementById('inst-modal-guide-box');
    if (guideBox) {
        guideBox.innerHTML = `
            <div class="guide-hero-top">
                <span class="guide-hero-title">策略作用与配置 Tips：${g.title}</span>
                <button class="tip-pill-btn" onclick="openStrategyGuideModal('${inst.archetype}', '${safeName}')">ⓘ 查看完整 6 维说明书 →</button>
            </div>
            <div class="guide-hero-summary">${g.overview}</div>
            <div class="guide-card-body" style="border-top:1px solid var(--border-hairline);padding-top:8px;">
                ${g.paramAdvice}
            </div>
        `;
    }

    const allSyms = Array.from(new Set([...(latestState?.rules || []).map(r => r.symbol), ...inst.symbols]));
    const sel = new Set(inst.symbols);
    document.getElementById('inst-sym-checkboxes').innerHTML = allSyms.map(sym => `
        <label class="check-pill">
            <input type="checkbox" name="inst-sym-cb" value="${sym}" ${sel.has(sym) ? 'checked' : ''} />
            <span class="mono">${sym}</span>
        </label>
    `).join('');

    openModal('modal-instance');
}

async function saveInstanceModal() {
    const id = document.getElementById('inst-id').value;
    const existing = (latestState?.instances || []).find(i => i.instance_id === id);
    if (!existing) return;
    try {
        const syms = Array.from(document.querySelectorAll('input[name="inst-sym-cb"]:checked')).map(el => el.value);
        const updated = Object.assign({}, existing, {
            name: document.getElementById('inst-name').value.trim(),
            stage: document.getElementById('inst-stage').value,
            order_notional_usd: document.getElementById('inst-notional').value,
            min_net_spread_bps: document.getElementById('inst-spread').value,
            depth_tier: document.getElementById('inst-depth').value,
            enabled: document.getElementById('inst-enabled').value === 'true',
            symbols: syms.length ? syms : existing.symbols
        });
        await apiFetch('/api/admin/instances', { method: 'PUT', body: JSON.stringify(updated) });
        closeModal('modal-instance');
        showToast(`策略【${updated.name}】参数已保存生效！`);
    } catch (e) { showToast(e.message, true); }
}

// ================= ACTION HANDLERS =================

async function togglePause() {
    try {
        const next = !(latestState?.stats?.engine_paused);
        const r = await apiFetch('/api/control/pause', { method: 'POST', body: JSON.stringify({ paused: next }) });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function tripCircuitBreaker() {
    try {
        await apiFetch('/api/control/circuit-breaker', {
            method: 'POST',
            body: JSON.stringify({ action: 'trip', reason: '管理员手动点击紧急停机' })
        });
        showToast('已触发紧急停机，所有自动发单已拦截');
    } catch (e) { showToast(e.message, true); }
}

async function resetCircuitBreaker() {
    try {
        await apiFetch('/api/control/circuit-breaker', {
            method: 'POST',
            body: JSON.stringify({ action: 'reset' })
        });
        showToast('已解除停机状态，恢复正常运行');
    } catch (e) { showToast(e.message, true); }
}

async function injectScenario(scenario) {
    try {
        const r = await apiFetch('/api/sim/inject', { method: 'POST', body: JSON.stringify({ scenario }) });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function settleFundingCycle() {
    try {
        const r = await apiFetch('/api/admin/positions/settle-funding', { method: 'POST' });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function closePosition(id) {
    try {
        const r = await apiFetch(`/api/admin/positions/${id}/close`, { method: 'POST' });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function sweepDust() {
    try {
        const r = await apiFetch('/api/admin/oms/dust/sweep', { method: 'POST' });
        showToast(`碎币归集完成：共处理 ${r.swept_count} 项，换回 +$${r.recovered_usd} USDT`);
    } catch (e) { showToast(e.message, true); }
}

async function toggleVenueIsolation(exchange) {
    try {
        const cur = (latestState?.risk?.isolated_venues || []).includes(exchange);
        await apiFetch('/api/admin/risk/isolate-venue', {
            method: 'POST',
            body: JSON.stringify({ exchange, isolated: !cur })
        });
        showToast(`${exchange.toUpperCase()} 交易所已${!cur ? '临时隔离暂停下单' : '恢复正常参与套利'}`);
    } catch (e) { showToast(e.message, true); }
}

async function ackAllAlerts() {
    try {
        await apiFetch('/api/admin/alerts/ack', { method: 'POST' });
        showToast('所有告警通知已标为已读');
    } catch (e) { showToast(e.message, true); }
}

async function instantiatePreset(tplId) {
    try {
        const r = await apiFetch(`/api/admin/presets/${tplId}/instantiate`, {
            method: 'POST',
            body: JSON.stringify({ stage: 'shadow_paper' })
        });
        showToast(`已成功添加策略【${localizeName(r.instance.name)}】，当前处于「模拟试跑」模式！`);
        switchView('adm-instances');
    } catch (e) { showToast(e.message, true); }
}

async function diagnoseAccount(accountId) {
    try {
        const r = await apiFetch(`/api/admin/accounts/${accountId}/diagnostics`, { method: 'POST' });
        showToast(`${accountId} 测试完成：延迟 ${r.report.rtt_ms} 毫秒，时间误差 ${r.report.server_clock_offset_ms} 毫秒`);
    } catch (e) { showToast(e.message, true); }
}

async function syncLiveCatalog() {
    try {
        const r = await apiFetch('/api/admin/catalog/sync', { method: 'POST' });
        showToast(`已成功从交易所同步 ${r.synced_count} 项最新下单精度规则`);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function toggleWalletHealth(exchange, symbol, open) {
    try {
        await apiFetch('/api/admin/catalog/wallet-status', {
            method: 'POST',
            body: JSON.stringify({ exchange, symbol_or_asset: symbol, deposit_enabled: open, withdraw_enabled: open })
        });
        showToast(`${exchange.toUpperCase()} 的 ${symbol} 充提状态已设为：${open ? '正常开放' : '维护暂停(禁止跨所搬砖)'}`);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function quickToggleRule(symbol, enabled) {
    const existing = (latestState?.rules || []).find(r => r.symbol === symbol);
    if (!existing) return;
    try {
        const next = Object.assign({}, existing, { enabled });
        const r = await apiFetch('/api/admin/rules', { method: 'PUT', body: JSON.stringify(next) });
        showToast(`${symbol} 已${enabled ? '启用并自动订阅行情' : '停用并退订行情释放带宽'} (+${r.topics_added} / -${r.topics_removed})`);
    } catch (e) { showToast(e.message, true); }
}

async function saveSubscriptionGovernor() {
    try {
        const payload = {
            default_depth_tier: document.getElementById('sub-tier').value,
            default_push_speed: document.getElementById('sub-speed').value,
            max_streams_per_ws_shard: Number(document.getElementById('sub-shard-max').value),
            subscribe_batch_size: Number(document.getElementById('sub-batch-sz').value),
            subscribe_batch_interval_ms: Number(document.getElementById('sub-batch-ms').value || 250),
            auto_prune_unused_topics: true
        };
        const r = await apiFetch('/api/admin/subscriptions/config', { method: 'PUT', body: JSON.stringify(payload) });
        showToast(`行情订阅设置已保存！当前共开启 ${r.subscriptions.total_ws_shards} 条连接，节省流量 ${r.subscriptions.bandwidth_saved_pct}%`);
    } catch (e) { showToast(e.message, true); }
}

async function promoteInstance(instanceId, nextStage) {
    const existing = (latestState?.instances || []).find(i => i.instance_id === instanceId);
    if (!existing) return;
    try {
        const updated = Object.assign({}, existing, { stage: nextStage });
        await apiFetch('/api/admin/instances', { method: 'PUT', body: JSON.stringify(updated) });
        showToast(`策略【${localizeName(existing.name)}】已切换为：${STAGE_LABELS[nextStage] || nextStage}`);
    } catch (e) { showToast(e.message, true); }
}

async function syncMacroHedge() {
    try {
        const r = await apiFetch('/api/admin/treasury/macro-hedge/sync', { method: 'POST' });
        showToast(`现货底仓保值对冲已开启：100% 覆盖 ($${r.macro_hedge.total_hedged_usd})`);
    } catch (e) { showToast(e.message, true); }
}

async function clearMacroHedge() {
    try {
        await apiFetch('/api/admin/treasury/macro-hedge', { method: 'DELETE' });
        showToast('已关闭现货底仓合约保值对冲');
    } catch (e) { showToast(e.message, true); }
}

async function initiateProtectedTransfer() {
    try {
        const payload = {
            from_exchange: document.getElementById('tx-from').value,
            to_exchange: document.getElementById('tx-to').value,
            asset: document.getElementById('tx-asset').value,
            amount: document.getElementById('tx-amt').value
        };
        const r = await apiFetch('/api/admin/treasury/transfer', { method: 'POST', body: JSON.stringify(payload) });
        showToast(`已自动优选【${r.transfer.chain}】网络转出（提币费 ${r.transfer.chain_fee}），在途资产受保护不会误触止损！`);
    } catch (e) { showToast(e.message, true); }
}

async function settleTransfer(id) {
    try {
        const r = await apiFetch(`/api/admin/treasury/transfer/${id}/settle`, { method: 'POST' });
        showToast(`资金已确认进入 ${r.transfer.to_exchange.toUpperCase()} 账户：+${r.transfer.net_arrival_amount} ${r.transfer.asset}`);
    } catch (e) { showToast(e.message, true); }
}

async function runLedgerReconcile() {
    try {
        const r = await apiFetch('/api/admin/treasury/reconcile', { method: 'POST' });
        showToast(`三家交易所余额核对完成：${r.reconciliation.status === 'RECONCILED_OK' ? '账目完全一致 (零误差)' : '发现余额差异'}`);
    } catch (e) { showToast(e.message, true); }
}

async function executeBacktest() {
    try {
        const payload = {
            symbol: document.getElementById('bt-sym').value,
            archetype: document.getElementById('bt-arch').value,
            initial_capital_usd: "50000",
            order_notional_usd: "1500",
            min_net_spread_bps: document.getElementById('bt-spread').value,
            network_latency_ms: Number(document.getElementById('bt-lat').value),
            fee_bps_per_leg: document.getElementById('bt-fee').value,
            ticks_count: Number(document.getElementById('bt-ticks').value)
        };
        const r = await apiFetch('/api/admin/backtest/run', { method: 'POST', body: JSON.stringify(payload) });
        const b = r.report;
        document.getElementById('bt-result-box').innerHTML =
            `<strong>回测结果报告（模拟延迟 ${b.network_latency_ms} 毫秒）：</strong><br/>` +
            `• 共发现机会 <strong>${b.total_signals}</strong> 次 → 成功抢到成交 <strong>${b.executed_trades}</strong> 笔（因网络延迟差价消失自动放弃 <strong>${b.missed_by_latency_decay}</strong> 笔）<br/>` +
            `• 交易胜率：<strong>${b.win_rate_pct}%</strong> ｜ 夏普比率：<strong>${b.sharpe_ratio}</strong> ｜ 最大回撤：<strong>$${b.max_drawdown_usd}</strong><br/>` +
            `• 扣除全部手续费后预计净赚：<strong class="${Number(b.net_pnl_usd) >= 0 ? 'pos' : 'neg'}">$${b.net_pnl_usd} (${b.return_pct}%)</strong>`;
        showToast('模拟回测计算完成');
    } catch (e) { showToast(e.message, true); }
}

async function saveMasterCeiling() {
    try {
        const payload = {
            ceiling_max_order_usd: document.getElementById('ceil-order').value,
            ceiling_max_exposure_usd: document.getElementById('ceil-exp').value,
            ceiling_max_daily_drawdown_usd: document.getElementById('ceil-dd').value,
            max_rational_spread_bps: document.getElementById('ceil-spread').value,
            max_stablecoin_depeg_bps: document.getElementById('ceil-depeg').value,
            max_volatility_bps_per_sec: document.getElementById('ceil-vol').value
        };
        await apiFetch('/api/admin/risk/ceiling', { method: 'PUT', body: JSON.stringify(payload) });
        showToast('最高安全红线设置已保存');
    } catch (e) { showToast(e.message, true); }
}

async function saveOperationalRisk() {
    try {
        const payload = {
            max_order_notional_usd: document.getElementById('rk-order').value,
            max_total_exposure_usd: document.getElementById('rk-exp').value,
            max_daily_drawdown_usd: document.getElementById('rk-dd').value,
            max_inventory_skew_pct: "78.0",
            max_book_staleness_ms: Number(document.getElementById('rk-stale').value),
            max_consecutive_failures: Number(document.getElementById('rk-fails').value),
            cooldown_ms_per_route: Number(document.getElementById('rk-cool').value),
            simulated_leg_failure_rate: 0.0
        };
        await apiFetch('/api/admin/config/risk', { method: 'PUT', body: JSON.stringify(payload) });
        showToast('日常风控限额已保存生效');
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function saveAlertsConfig() {
    try {
        const payload = {
            enabled: true,
            feishu_webhook_url: document.getElementById('al-feishu').value.trim(),
            slack_webhook_url: document.getElementById('al-slack').value.trim(),
            telegram_bot_token: document.getElementById('al-tg-tok').value.trim(),
            telegram_chat_id: document.getElementById('al-tg-chat').value.trim(),
            notify_on_rollback: document.getElementById('al-on-rb').checked,
            notify_on_circuit_breaker: document.getElementById('al-on-cb').checked,
            notify_on_skew: document.getElementById('al-on-sk').checked
        };
        await apiFetch('/api/admin/config/alerts', { method: 'PUT', body: JSON.stringify(payload) });
        showToast('消息通知机器人设置已保存');
    } catch (e) { showToast(e.message, true); }
}

async function sendTestWebhook() {
    try {
        const r = await apiFetch('/api/admin/alerts/test', { method: 'POST' });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function rollbackConfig(ver) {
    try {
        const r = await apiFetch(`/api/admin/config/rollback/${ver}`, { method: 'POST' });
        showToast(`已成功恢复到历史配置 v${ver}（生成新记录 v${r.version}）`);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function resetFactoryDefaults() {
    try {
        await apiFetch('/api/admin/config/reset', { method: 'POST' });
        showToast('已恢复出厂默认配置');
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

function connectWebSocket() {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${proto}//${window.location.host}/ws`);
    const badge = document.getElementById('badge-ws');

    ws.onopen = () => {
        badge.className = 'tag tag-positive';
        badge.innerHTML = '<span class="dot"></span>实时连接正常';
    };
    ws.onmessage = ev => {
        try {
            const payload = JSON.parse(ev.data);
            renderDashboard(payload);
        } catch (_) {}
    };
    ws.onclose = () => {
        badge.className = 'tag tag-warning';
        badge.innerHTML = '<span class="dot warn"></span>正在重连...';
        setTimeout(connectWebSocket, 1500);
    };
}

window.addEventListener('DOMContentLoaded', async () => {
    const roleSel = document.getElementById('rbac-role-select');
    if (roleSel) roleSel.value = simulatedRole;
    applyAppearance();
    applyLanguage();
    selectInlineStrategyGuide('spatial_taker_taker');
    switchPortal(currentPortal);

    try {
        const init = await apiFetch('/api/state');
        renderDashboard(init);
    } catch (_) {}

    connectWebSocket();
});
