let currentPortal = window.location.pathname.startsWith('/admin') ? 'admin' : 'desk';
let currentView = currentPortal === 'admin' ? 'adm-wizard' : 'desk-overview';
let currentLang = localStorage.getItem('arb_lang') || 'zh';
let simulatedRole = localStorage.getItem('arb_role') || 'super_admin';
let adminDarkTheme = localStorage.getItem('arb_admin_dark') === 'true';
let latestState = null;
let catalogSpecsCache = [];
let presetsCache = [];

const ADMIN_PAGE_META = {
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
        grp_desk: '实时行情与收益监控',
        d_overview: '实时监控大盘',
        d_market: '盘口行情与订阅状态',
        d_deriv: '合约对冲持仓监控',
        d_oms: '成交记录与碎股归集',
        d_waterfall: '收益明细与衰减统计',
        d_shields: '异常保护与告警记录',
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
        grp_desk: 'Live Monitoring',
        d_overview: 'Live Overview',
        d_market: 'Orderbooks & WS Status',
        d_deriv: 'Hedged Positions',
        d_oms: 'Trade History & Dust',
        d_waterfall: 'PnL Breakdown & Decay',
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

function switchPortal(portal) {
    currentPortal = portal;
    const shell = document.getElementById('app-shell');
    const deskNav = document.getElementById('nav-portal-desk');
    const admNav = document.getElementById('nav-portal-admin');
    const bDesk = document.getElementById('btn-portal-desk');
    const bAdm = document.getElementById('btn-portal-admin');
    const breadBar = document.getElementById('admin-breadcrumb-bar');

    if (portal === 'admin') {
        shell.classList.add('admin-mode');
        deskNav.classList.add('hidden');
        admNav.classList.remove('hidden');
        breadBar.classList.remove('hidden');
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
        breadBar.classList.add('hidden');
        bAdm.className = 'portal-tab';
        bDesk.className = 'portal-tab active-desk';
        if (!currentView.startsWith('desk-')) switchView('desk-overview');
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

    if (viewId.startsWith('adm-')) {
        updateAdminHeader(viewId);
        refreshAdminExtras();
    }
}

function toggleLanguage() {
    currentLang = currentLang === 'zh' ? 'en' : 'zh';
    localStorage.setItem('arb_lang', currentLang);
    applyLanguage();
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
        pegEl.textContent = `稳定币实时汇率 USDC: ${rk.usdc_usdt_peg} · FDUSD: ${rk.fdusd_usdt_peg} (${rk.stablecoin_peg_healthy ? '锚定正常' : '脱锚警报!'})`;
    }

    const cb = document.getElementById('cb-banner');
    if (rk.circuit_breaker_active) {
        cb.classList.add('visible');
        document.getElementById('cb-reason').textContent = `紧急风控停机中：${rk.circuit_breaker_reason || '手动停机'}`;
    } else {
        cb.classList.remove('visible');
    }

    // Desk KPIs
    document.getElementById('kpi-nav').textContent = `$${fmtNum(tr.total_protected_nav_usd, 2)}`;
    document.getElementById('kpi-inflight').textContent = `账户余额: $${fmtNum(tr.wallet_equity_usd, 0)} · 提币在途: $${fmtNum(tr.in_flight_usd, 0)}`;

    const pnlVal = Number(st.cumulative_pnl_usd);
    const pnlEl = document.getElementById('kpi-pnl');
    pnlEl.textContent = `${pnlVal >= 0 ? '+' : ''}$${fmtNum(pnlVal, 4)}`;
    pnlEl.className = `kpi-value ${pnlVal >= 0 ? 'pos' : 'neg'}`;
    document.getElementById('kpi-fees').textContent = `累计手续费: $${fmtNum(st.cumulative_fees_usd, 4)}`;

    document.getElementById('kpi-winrate').textContent = `${st.win_rate_pct}%`;
    document.getElementById('kpi-pf').textContent = `盈亏比: ${st.profit_factor} · 捕获率: ${st.edge_capture_ratio_pct}%`;

    document.getElementById('kpi-decay').textContent = `${s.alpha_decay.survival_rate_50ms_pct}%`;
    document.getElementById('kpi-decay-sub').textContent = `50ms平均衰减: ${s.alpha_decay.avg_decay_50ms_bps} bps`;

    document.getElementById('kpi-fills').textContent = `${st.trades_filled} / ${st.trades_rolled_back}`;
    document.getElementById('kpi-lat').textContent = `平均耗时: ${st.avg_latency_us} 微秒`;

    document.getElementById('kpi-dd').textContent = `$${fmtNum(st.max_drawdown_usd, 2)}`;
    document.getElementById('kpi-dd-cap').textContent = `最高亏损红线: $${fmtNum(rk.master_ceiling.ceiling_max_daily_drawdown_usd, 0)}`;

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
    const span = (maxV - minV) || 1;
    const W = 640, H = 165;
    const pts = vals.map((v, idx) => {
        const x = curve.length === 1 ? W : (idx / (curve.length - 1)) * W;
        const y = H - ((v - minV) / span) * (H - 18) - 8;
        return `${x.toFixed(1)},${y.toFixed(1)}`;
    });
    document.getElementById('pnl-line').setAttribute('d', `M ${pts.join(' L ')}`);
    document.getElementById('pnl-area').setAttribute('d', `M 0,${H} L ${pts.join(' L ')} L ${W},${H} Z`);
}

function renderDeskInstances(instances) {
    const tb = document.getElementById('desk-instances-tbody');
    tb.innerHTML = instances.map(i => {
        const stCls = i.stage === 'production_live' ? 'tag-positive' : (i.stage === 'shadow_paper' ? 'tag-cyan' : 'tag-warning');
        const pnl = Number(i.realized_pnl_usd);
        return `<tr>
            <td><strong>${localizeName(i.name)}</strong><div class="muted">${DEPTH_LABELS[i.depth_tier] || i.depth_tier} · ${i.symbols.join(', ')}</div></td>
            <td><span class="tag ${stCls}">${STAGE_LABELS[i.stage] || i.stage}</span></td>
            <td class="num">${i.trades_count} / ${i.shadow_signals_count}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}">${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</td>
        </tr>`;
    }).join('');
}

function renderOpportunities(opps, total) {
    document.getElementById('opps-meta').textContent = `累计发现 ${total} 次净赚钱机会`;
    const tb = document.getElementById('opps-tbody');
    if (!opps.length) {
        tb.innerHTML = `<tr><td colspan="8" class="muted">正在实时监控各交易所买卖盘差价与合约资金费率...</td></tr>`;
        return;
    }
    tb.innerHTML = opps.slice(0, 15).map(o => `<tr>
        <td class="mono muted">${fmtTime(o.detected_at_ms)}</td>
        <td><span class="tag tag-cyan">${o.strategy}</span></td>
        <td class="mono">${o.summary}</td>
        <td class="num">${bpsToPctText(o.gross_edge_bps)}</td>
        <td class="num muted">${o.estimated_fees_bps} bps</td>
        <td class="num pos">+${bpsToPctText(o.net_edge_bps)}</td>
        <td class="num">$${fmtNum(o.notional_usd, 2)}</td>
        <td class="num pos">+$${fmtNum(o.expected_profit_usd, 4)}</td>
    </tr>`).join('');
}

function renderWsShards(sub) {
    document.getElementById('ws-gov-meta').textContent =
        `已订阅 ${sub.active_topics_count} 个频道 · 自动退订闲置 ${sub.pruned_idle_topics_count} 个 · 节省带宽 ${sub.bandwidth_saved_pct}%`;
    document.getElementById('ws-shards-tbody').innerHTML = sub.shards.map(sh => `<tr>
        <td class="mono cyan-text">${sh.shard_id}</td>
        <td>${sh.exchange.toUpperCase()}</td>
        <td class="num">${sh.stream_count} / 上限${sh.max_capacity}</td>
        <td class="num">${sh.estimated_kbps} kbps</td>
        <td class="mono muted">${sh.topics.slice(0, 3).join(', ')}${sh.topics.length > 3 ? '...' : ''}</td>
    </tr>`).join('');
}

function renderBooksAndFunding(books, funding) {
    document.getElementById('funding-tbody').innerHTML = funding.map(f => {
        const bps = (Number(f.funding_rate) * 10000).toFixed(2);
        const apr = (Number(f.funding_rate) * 3 * 365 * 100).toFixed(1);
        return `<tr>
            <td class="mono"><strong>${f.symbol}</strong></td>
            <td>${f.exchange.toUpperCase()}</td>
            <td class="num ${bps >= 0 ? 'pos' : 'neg'}">${bps} bps</td>
            <td class="num ${apr >= 25 ? 'pos' : ''}">${apr}%</td>
            <td class="num">$${fmtNum(f.mark_price, 2)}</td>
            <td><span class="tag ${f.source === 'live_ws' ? 'tag-positive' : ''}">${f.source === 'live_ws' ? '实盘WS' : '模拟'}</span></td>
        </tr>`;
    }).join('');

    document.getElementById('books-tbody').innerHTML = books.slice(0, 28).map(b => {
        const bid = b.bids[0]?.price || 0;
        const ask = b.asks[0]?.price || 0;
        const spreadBps = bid > 0 ? (((ask - bid) / bid) * 10000).toFixed(2) : '0.00';
        const bidDepth = b.bids.reduce((acc, l) => acc + Number(l.price) * Number(l.quantity), 0);
        const askDepth = b.asks.reduce((acc, l) => acc + Number(l.price) * Number(l.quantity), 0);
        return `<tr>
            <td class="mono"><strong>${b.symbol}</strong></td>
            <td><span class="tag">${b.instrument === 'spot' ? '现货' : '永续合约'}</span></td>
            <td>${b.exchange.toUpperCase()}</td>
            <td class="num pos">${bid}</td>
            <td class="num neg">${ask}</td>
            <td class="num">${spreadBps} bps</td>
            <td class="num muted">$${fmtNum(bidDepth, 0)}</td>
            <td class="num muted">$${fmtNum(askDepth, 0)}</td>
            <td><span class="tag ${b.source === 'live_ws' ? 'tag-positive' : ''}">${b.source === 'live_ws' ? '实盘WS' : '模拟'}</span></td>
        </tr>`;
    }).join('');
}

function renderPositions(positions) {
    const tb = document.getElementById('positions-tbody');
    if (!positions.length) {
        tb.innerHTML = `<tr><td colspan="11" class="muted">当前没有持仓中的合约对冲单；可在【实时监控大盘】点「模拟高资金费率机会」自动建仓体验。</td></tr>`;
        return;
    }
    tb.innerHTML = positions.map(p => {
        const dist = Number(p.distance_to_liq_pct);
        const distCls = dist < 18 ? 'neg' : (dist < 25 ? 'warn-text' : 'pos');
        const pnl = Number(p.net_pnl_usd);
        return `<tr>
            <td class="mono"><strong>${p.exchange.toUpperCase()} ${p.symbol}</strong> (每${p.funding_interval_hours}小时收息)</td>
            <td><span class="tag ${p.status === 'open' ? 'tag-positive' : ''}">${p.status === 'open' ? '持仓收息中' : '已平仓'}</span></td>
            <td class="num">${p.base_qty} ($${fmtNum(p.notional_usd, 0)})</td>
            <td class="num">${p.leverage}倍 / ${p.margin_ratio_pct}%</td>
            <td class="num ${distCls}">${p.distance_to_liq_pct}%</td>
            <td>${renderAdlLights(p.adl_lights || 2)}</td>
            <td class="num">${p.breakeven_days} 天</td>
            <td class="num pos">${p.current_apr_pct}%</td>
            <td class="num pos">+$${fmtNum(p.accrued_funding_usd, 4)}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}">${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</td>
            <td>${p.status === 'open' ? `<button class="btn btn-xs btn-danger" onclick="closePosition('${p.id}')">一键双边平仓</button>` : '<span class="muted">已结束</span>'}</td>
        </tr>`;
    }).join('');
}

function renderOmsAndTriangles(dust, triangles, execs) {
    const dtb = document.getElementById('dust-tbody');
    dtb.innerHTML = dust.length ? dust.map(d => `<tr>
        <td>${d.exchange.toUpperCase()}</td>
        <td class="mono">${d.asset}</td>
        <td class="num">${d.dust_qty}</td>
        <td class="num">$${d.estimated_usd}</td>
        <td><span class="tag ${d.sweepable ? 'tag-positive' : ''}">${d.sweepable ? '满$5可换回USDT' : '未满$5累计中'}</span></td>
    </tr>`).join('') : `<tr><td colspan="5" class="muted">当前没有零散碎币残余</td></tr>`;

    document.getElementById('triangles-tbody').innerHTML = triangles.map(t => `<tr>
        <td class="mono cyan-text">${t.name}</td>
        <td>${t.quote_asset}</td>
        <td class="mono">${t.leg1_symbol}</td>
        <td class="mono">${t.leg2_symbol}</td>
        <td class="mono">${t.leg3_symbol}</td>
    </tr>`).join('');

    document.getElementById('execs-tbody').innerHTML = execs.slice(0, 25).map(e => {
        const pnl = Number(e.realized_pnl_usd);
        const stCls = e.status === 'filled' ? 'tag-positive' : 'tag-warning';
        const stText = e.status === 'filled' ? '双边成功' : '单边失败已自动平仓';
        return `<tr>
            <td class="mono muted">${fmtTime(e.timestamp_ms)}</td>
            <td><span class="tag">${e.strategy}</span></td>
            <td><span class="tag ${stCls}">${stText}</span></td>
            <td class="mono">${e.summary}</td>
            <td class="num">$${fmtNum(e.notional_usd, 2)}</td>
            <td class="num muted">$${fmtNum(e.total_fees_usd, 4)}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}">${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</td>
            <td class="num muted">${e.total_latency_us} us</td>
        </tr>`;
    }).join('');
}

function renderWaterfallAndDecay(wf, decay) {
    const items = [
        { label: '➕ 搬砖与三角毛差价收入', val: wf.gross_spread_usd, cls: 'pos' },
        { label: '➕ 永续合约资金费利息收入', val: wf.funding_income_usd, cls: 'pos' },
        { label: '➕ 挂单做市负费率返佣收入', val: wf.maker_rebates_usd, cls: 'pos' },
        { label: '➕ 期现基差回归盈亏', val: wf.basis_convergence_usd, cls: 'cyan-text' },
        { label: '➖ 交易手续费总支出', val: -Math.abs(Number(wf.taker_fees_usd)), cls: 'neg' },
        { label: '➖ 盘口滑点损耗成本', val: -Math.abs(Number(wf.slippage_cost_usd)), cls: 'neg' },
        { label: '➖ 单边失败应急平仓磨损', val: -Math.abs(Number(wf.rollback_friction_usd)), cls: 'warn-text' },
        { label: '〓 最终落袋净利润', val: wf.net_realized_pnl_usd, cls: Number(wf.net_realized_pnl_usd) >= 0 ? 'pos' : 'neg' }
    ];
    document.getElementById('waterfall-cards').innerHTML = items.map(it => {
        const v = Number(it.val || 0);
        return `<div class="wf-item">
            <div class="kpi-label">${it.label}</div>
            <div class="kpi-value ${it.cls}">${v >= 0 ? '+' : ''}$${fmtNum(v, 4)}</div>
        </div>`;
    }).join('');

    const rows = [];
    Object.entries(wf.by_strategy || {}).forEach(([k, v]) => rows.push(['按套利策略', k, v]));
    Object.entries(wf.by_symbol || {}).forEach(([k, v]) => rows.push(['按交易币对', k, v]));
    Object.entries(wf.by_exchange || {}).forEach(([k, v]) => rows.push(['按交易所', k, v]));
    document.getElementById('attribution-tbody').innerHTML = rows.length ? rows.map(([dim, name, v]) => {
        const n = Number(v);
        return `<tr><td>${dim}</td><td class="mono"><strong>${name}</strong></td><td class="num ${n >= 0 ? 'pos' : 'neg'}">${n >= 0 ? '+' : ''}$${fmtNum(n, 4)}</td></tr>`;
    }).join('') : `<tr><td colspan="3" class="muted">等待成交后自动生成分项统计...</td></tr>`;

    document.getElementById('decay-tbody').innerHTML = (decay.recent_samples || []).map(s => `<tr>
        <td class="mono">${s.route_key}</td>
        <td class="num pos">+${s.initial_net_edge_bps} bps</td>
        <td class="num">${s.edge_after_50ms_bps} bps</td>
        <td class="num muted">${s.edge_after_150ms_bps} bps</td>
        <td><span class="tag ${s.survived_50ms ? 'tag-positive' : 'tag-negative'}">${s.survived_50ms ? '来得及成交' : '已消失'}</span></td>
    </tr>`).join('') || `<tr><td colspan="5" class="muted">触发信号后系统会自动测试 50 毫秒与 150 毫秒后的残余利润...</td></tr>`;
}

function renderShieldsAndAlerts(rk, alerts) {
    const shields = [
        {
            title: '1. 防暂停充提假差价保护',
            status: '保护中',
            cls: 'tag-positive',
            desc: `当跨所差价异常超过 ${(rk.master_ceiling.max_rational_spread_bps / 100).toFixed(2)}% (${rk.master_ceiling.max_rational_spread_bps} bps) 或检测到充提暂停时自动拒单，防买进提不出来。`
        },
        {
            title: '2. 防稳定币暴跌脱锚保护',
            status: rk.stablecoin_peg_healthy ? '汇率正常' : '已停机保护',
            cls: rk.stablecoin_peg_healthy ? 'tag-positive' : 'tag-negative',
            desc: `实时监控 USDC (${rk.usdc_usdt_peg}) 与 FDUSD (${rk.fdusd_usdt_peg})，偏离 1 美元超过 ${(rk.master_ceiling.max_stablecoin_depeg_bps / 100).toFixed(2)}% 立即停机。`
        },
        {
            title: '3. 单交易所故障独立隔离',
            status: (rk.isolated_venues || []).length ? `已隔离: ${rk.isolated_venues.join(',')}` : '三所全部正常',
            cls: (rk.isolated_venues || []).length ? 'tag-warning' : 'tag-positive',
            desc: '某一家交易所接口卡顿或维护时，只暂停该交易所，另外两家正常的交易所继续赚钱。'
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
        <td><span class="tag">${r.strategy}</span></td>
        <td class="mono">${r.route_key}</td>
        <td class="neg">${r.reason}</td>
    </tr>`).join('') || `<tr><td colspan="4" class="muted">目前没有被风控拦截的订单</td></tr>`;

    document.getElementById('alerts-tbody').innerHTML = (alerts || []).slice(0, 15).map(a => `<tr>
        <td class="mono muted">${fmtTime(a.timestamp_ms)}</td>
        <td><span class="tag ${a.severity === 'critical' ? 'tag-negative' : 'tag-warning'}">${a.severity}</span></td>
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
        return `<tr>
            <td><strong>${localizeName(i.name)}</strong><div class="mono muted">${i.instance_id}</div></td>
            <td>${ARCH_LABELS[i.archetype] || i.archetype}</td>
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
                <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:6px;">
                    <strong style="font-size:14px;">${currentLang === 'en' ? p.title_en : p.title_zh}</strong>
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
    switchPortal(currentPortal);

    try {
        const init = await apiFetch('/api/state');
        renderDashboard(init);
    } catch (_) {}

    connectWebSocket();
});
