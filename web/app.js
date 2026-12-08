let currentPortal = window.location.pathname.startsWith('/admin') ? 'admin' : 'desk';
let currentView = currentPortal === 'admin' ? 'adm-wizard' : 'desk-overview';
let currentLang = localStorage.getItem('arb_lang') || 'zh';
let simulatedRole = localStorage.getItem('arb_role') || 'super_admin';
let latestState = null;
let catalogSpecsCache = [];
let presetsCache = [];

const I18N = {
    zh: {
        brand_sub: '机构级多所量化套利引擎',
        portal_desk: '交易作战台 /desk',
        portal_admin: '管理后台 /admin',
        grp_desk: 'Portal A · 交易员实时作战台',
        grp_admin: 'Portal B · 独立配置与风控后台',
        d_overview: '实时作战大盘',
        d_market: '多档行情与 WS 分片',
        d_deriv: '衍生品对冲与强平监控',
        d_oms: '订单簿记与碎股归集',
        d_waterfall: '收益瀑布与衰减分析',
        d_shields: '5重黑天鹅盾牌与告警',
        a_wizard: '1. 开箱向导与模板广场',
        a_accounts: '2. 多账户与加密金库',
        a_catalog: '3. 标的字典与精度中心',
        a_rules: '4. 币对×账户规则矩阵',
        a_subs: '5. 深度分级与订阅治理',
        a_inst: '6. 策略工厂与灰度晋升',
        a_treasury: '7. 跨链资金与底仓对冲',
        a_backtest: '8. 回测实验室与风控硬顶',
        a_system: '9. 角色权限与版本回滚',
        k_nav: '受保护总净值 (含在途)',
        k_pnl: '累计净收益 (Net PnL)',
        k_win: '胜率 / 盈亏比',
        k_decay: '50ms 信号存活率',
        k_fills: '原子成交 / 应急回滚',
        k_dd: '最大回撤 / 风控硬顶',
        p_drills: '作战演练与故障注入台 (真实引擎执行验证)',
        p_curve: '累计已实现净收益曲线 (USD)',
        p_inst_live: '运行中策略实例矩阵 (Canary / Shadow / Live)',
        p_opps: '实时净正套利信号扫描器 (扣除 VIP 费率 + 滑点 + 库存偏斜纠偏)'
    },
    en: {
        brand_sub: 'Institutional Multi-CEX Engine',
        portal_desk: 'Trading Desk /desk',
        portal_admin: 'Admin Console /admin',
        grp_desk: 'Portal A · Real-Time Trading Desk',
        grp_admin: 'Portal B · Admin Control Console',
        d_overview: 'Live Desk Overview',
        d_market: 'L2/BBO Matrix & WS Shards',
        d_deriv: 'Derivatives & Liq Monitor',
        d_oms: 'OMS Blotter & Dust Sweeper',
        d_waterfall: 'PnL Waterfall & Alpha Decay',
        d_shields: '5 Black-Swan Shields & Alerts',
        a_wizard: '1. Onboarding & Presets',
        a_accounts: '2. Multi-Account Vault',
        a_catalog: '3. Instrument Catalog & Sync',
        a_rules: '4. Symbol×Account Rule Matrix',
        a_subs: '5. Depth & WS Shard Governor',
        a_inst: '6. Strategy Factory & Canary',
        a_treasury: '7. Treasury & Macro Beta Hedge',
        a_backtest: '8. Backtest & Risk Ceilings',
        a_system: '9. RBAC & Version Rollback',
        k_nav: 'Protected NAV (Incl. In-Flight)',
        k_pnl: 'Net Realized PnL',
        k_win: 'Win Rate / Profit Factor',
        k_decay: '50ms Signal Survival',
        k_fills: 'Atomic Fills / Rollbacks',
        k_dd: 'Max Drawdown / Ceiling',
        p_drills: 'Execution Drills & Fault Injection Harness',
        p_curve: 'Cumulative Realized Net PnL Curve (USD)',
        p_inst_live: 'Active Strategy Instances (Shadow / Canary / Live)',
        p_opps: 'Live Net-Positive Opportunity Scanner (Post-Fee, Slippage & Skew)'
    }
};

function showToast(msg, isError = false) {
    const el = document.getElementById('toast');
    if (!el) return;
    el.textContent = msg;
    el.className = isError ? 'toast show error' : 'toast show';
    setTimeout(() => { el.className = 'toast'; }, 3400);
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
        throw new Error(data.error || data.message || `HTTP ${res.status}`);
    }
    return data;
}

function switchPortal(portal) {
    currentPortal = portal;
    const shell = document.getElementById('app-shell');
    const deskNav = document.getElementById('nav-portal-desk');
    const admNav = document.getElementById('nav-portal-admin');
    const bDesk = document.getElementById('btn-portal-desk');
    const bAdm = document.getElementById('btn-portal-admin');

    if (portal === 'admin') {
        shell.classList.add('admin-mode');
        deskNav.classList.add('hidden');
        admNav.classList.remove('hidden');
        bDesk.className = 'portal-tab';
        bAdm.className = 'portal-tab active-admin';
        if (!currentView.startsWith('adm-')) switchView('adm-wizard');
        if (window.history && window.location.pathname !== '/admin') {
            window.history.replaceState({}, '', '/admin');
        }
        refreshAdminExtras();
    } else {
        shell.classList.remove('admin-mode');
        admNav.classList.add('hidden');
        deskNav.classList.remove('hidden');
        bAdm.className = 'portal-tab';
        bDesk.className = 'portal-tab active-desk';
        if (!currentView.startsWith('desk-')) switchView('desk-overview');
        if (window.history && window.location.pathname !== '/desk') {
            window.history.replaceState({}, '', '/desk');
        }
    }
}

function switchView(viewId) {
    currentView = viewId;
    document.querySelectorAll('.view-pane').forEach(p => p.classList.remove('active'));
    const target = document.getElementById(`view-${viewId}`);
    if (target) target.classList.add('active');

    document.querySelectorAll('.side-btn').forEach(b => {
        b.classList.toggle('active', b.getAttribute('data-view') === viewId);
    });

    if (viewId === 'adm-catalog' || viewId === 'adm-wizard' || viewId === 'adm-system') {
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
    showToast(`RBAC 权限视角已切换至: ${role}`);
}

function updateRbacHint() {
    const hints = {
        super_admin: '当前视角: SuperAdmin — 拥有多账户加密金库、风控硬顶、策略灰度及回滚全部权限',
        risk_officer: '当前视角: RiskOfficer (风控总监) — 可设定单笔/总敞口/日回撤硬顶与黑天鹅阈值，禁止改 API 私钥',
        quant_operator: '当前视角: QuantOperator (量化交易员) — 可调策略与币对规则，但若尝试突破风控总监硬顶将被 HTTP 403 拦截',
        viewer: '当前视角: Viewer (只读审计员) — 仅允许查看实时盘口与收益归因，任何写操作均被 RBAC 403 拒绝'
    };
    const el = document.getElementById('rbac-hint');
    if (el) el.textContent = hints[simulatedRole] || hints.super_admin;
}

function fmtTime(ms) {
    if (!ms) return '--';
    return new Date(ms).toLocaleTimeString();
}

function fmtNum(v, dp = 2) {
    const n = Number(v || 0);
    return n.toLocaleString(undefined, { minimumFractionDigits: dp, maximumFractionDigits: dp });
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
    document.getElementById('side-ws-saved').textContent = `${s.subscriptions.bandwidth_saved_pct}% (${s.subscriptions.active_topics_count} topics)`;
    document.getElementById('side-uptime').textContent = `${st.uptime_secs}s`;

    document.getElementById('badge-exec-mode').textContent = `EXEC: ${String(st.execution_mode).toUpperCase()}`;
    document.getElementById('badge-feed-mode').textContent = `FEED: ${String(st.feed_mode).toUpperCase()}`;
    document.getElementById('btn-pause').textContent = st.engine_paused ? '恢复发单' : '暂停发单';

    document.getElementById('badge-opps').textContent = st.opportunities_detected;
    document.getElementById('badge-topics').textContent = s.subscriptions.active_topics_count;
    document.getElementById('badge-positions').textContent = st.open_positions_count;
    document.getElementById('badge-execs').textContent = s.recent_executions.length;
    document.getElementById('badge-accounts').textContent = s.accounts.length;
    document.getElementById('badge-instances').textContent = s.instances.length;

    const alBadge = document.getElementById('badge-alerts');
    alBadge.textContent = st.unacknowledged_alerts_count;
    alBadge.className = st.unacknowledged_alerts_count > 0 ? 'nav-count alert' : 'nav-count';

    // Gateway pills
    const gwEl = document.getElementById('gateway-pills');
    gwEl.innerHTML = s.venue_health.map(v => {
        const isolated = (rk.isolated_venues || []).includes(v.exchange);
        const cls = isolated ? 'tag-negative' : (v.status === 'LIVE_WS' ? 'tag-positive' : 'tag-warning');
        const label = isolated ? 'ISOLATED' : v.status;
        return `<span class="tag ${cls}">${v.exchange}: ${label} (${v.total_messages})</span>`;
    }).join('');

    // Peg strip
    document.getElementById('peg-strip').textContent =
        `USDC/USDT: ${rk.usdc_usdt_peg} · FDUSD/USDT: ${rk.fdusd_usdt_peg} · Peg Shield: ${rk.stablecoin_peg_healthy ? 'HEALTHY' : 'DEPEG ALERT!'}`;

    // Circuit breaker banner
    const cb = document.getElementById('cb-banner');
    if (rk.circuit_breaker_active) {
        cb.classList.add('visible');
        document.getElementById('cb-reason').textContent = `风控熔断激活: ${rk.circuit_breaker_reason || 'Manual Stop'}`;
    } else {
        cb.classList.remove('visible');
    }

    // KPIs
    document.getElementById('kpi-nav').textContent = `$${fmtNum(tr.total_protected_nav_usd, 2)}`;
    document.getElementById('kpi-inflight').textContent = `钱包: $${fmtNum(tr.wallet_equity_usd, 0)} · 在途: $${fmtNum(tr.in_flight_usd, 0)}`;

    const pnlVal = Number(st.cumulative_pnl_usd);
    const pnlEl = document.getElementById('kpi-pnl');
    pnlEl.textContent = `${pnlVal >= 0 ? '+' : ''}$${fmtNum(pnlVal, 4)}`;
    pnlEl.className = `kpi-value ${pnlVal >= 0 ? 'pos' : 'neg'}`;
    document.getElementById('kpi-fees').textContent = `累计手续费: $${fmtNum(st.cumulative_fees_usd, 4)}`;

    document.getElementById('kpi-winrate').textContent = `${st.win_rate_pct}%`;
    document.getElementById('kpi-pf').textContent = `PF: ${st.profit_factor} · 捕获率: ${st.edge_capture_ratio_pct}%`;

    document.getElementById('kpi-decay').textContent = `${s.alpha_decay.survival_rate_50ms_pct}%`;
    document.getElementById('kpi-decay-sub').textContent = `平均50ms衰减: ${s.alpha_decay.avg_decay_50ms_bps} bps`;

    document.getElementById('kpi-fills').textContent = `${st.trades_filled} / ${st.trades_rolled_back}`;
    document.getElementById('kpi-lat').textContent = `平均耗时: ${st.avg_latency_us} us`;

    document.getElementById('kpi-dd').textContent = `$${fmtNum(st.max_drawdown_usd, 2)}`;
    document.getElementById('kpi-dd-cap').textContent = `总监硬顶: $${fmtNum(rk.master_ceiling.ceiling_max_daily_drawdown_usd, 0)}`;

    renderPnlSvg(s.pnl_curve);
    renderDeskInstances(s.instances);
    renderOpportunities(s.recent_opportunities, st.opportunities_detected);
    renderWsShards(s.subscriptions);
    renderBooksAndFunding(s.books, s.funding);
    renderPositions(s.positions);
    renderOmsAndTriangles(s.dust, s.discovered_triangles, s.recent_executions);
    renderWaterfallAndDecay(s.waterfall, s.alpha_decay);
    renderShieldsAndAlerts(rk, s.alerts);

    // Admin live tables
    renderAccountsTable(s.accounts);
    renderRulesTable(s.rules);
    renderSubscriptionTopics(s.subscriptions);
    renderAdminInstances(s.instances);
    renderTreasuryView(s.treasury);
}

function renderPnlSvg(curve) {
    if (!curve || curve.length === 0) return;
    document.getElementById('chart-meta').textContent = `${curve.length} pts`;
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
            <td><strong>${i.name}</strong><div class="muted mono">${i.depth_tier} · ${i.symbols.join(',')}</div></td>
            <td><span class="tag ${stCls}">${i.stage}</span></td>
            <td class="num">${i.trades_count} / ${i.shadow_signals_count}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}">${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</td>
        </tr>`;
    }).join('');
}

function renderOpportunities(opps, total) {
    document.getElementById('opps-meta').textContent = `${total} total signals`;
    const tb = document.getElementById('opps-tbody');
    if (!opps.length) {
        tb.innerHTML = `<tr><td colspan="8" class="muted">正在实时扫描多所价差与资金费率机会...</td></tr>`;
        return;
    }
    tb.innerHTML = opps.slice(0, 15).map(o => `<tr>
        <td class="mono muted">${fmtTime(o.detected_at_ms)}</td>
        <td><span class="tag tag-cyan">${o.strategy}</span></td>
        <td class="mono">${o.summary}</td>
        <td class="num">${o.gross_edge_bps}</td>
        <td class="num muted">${o.estimated_fees_bps}</td>
        <td class="num pos">+${o.net_edge_bps}</td>
        <td class="num">$${fmtNum(o.notional_usd, 2)}</td>
        <td class="num pos">+$${fmtNum(o.expected_profit_usd, 4)}</td>
    </tr>`).join('');
}

function renderWsShards(sub) {
    document.getElementById('ws-gov-meta').textContent =
        `活跃 Topic: ${sub.active_topics_count} · 自动裁剪闲置: ${sub.pruned_idle_topics_count} · 节省带宽: ${sub.bandwidth_saved_pct}%`;
    document.getElementById('ws-shards-tbody').innerHTML = sub.shards.map(sh => `<tr>
        <td class="mono cyan-text">${sh.shard_id}</td>
        <td>${sh.exchange.toUpperCase()}</td>
        <td class="num">${sh.stream_count} / ${sh.max_capacity}</td>
        <td class="num">${sh.subscribe_batches_count} 批</td>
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
            <td><span class="tag ${f.source === 'live_ws' ? 'tag-positive' : ''}">${f.source}</span></td>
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
            <td><span class="tag">${b.instrument}</span></td>
            <td>${b.exchange.toUpperCase()}</td>
            <td class="num pos">${bid}</td>
            <td class="num neg">${ask}</td>
            <td class="num">${spreadBps} bps</td>
            <td class="num muted">$${fmtNum(bidDepth, 0)}</td>
            <td class="num muted">$${fmtNum(askDepth, 0)}</td>
            <td><span class="tag ${b.source === 'live_ws' ? 'tag-positive' : ''}">${b.source}</span></td>
        </tr>`;
    }).join('');
}

function renderPositions(positions) {
    const tb = document.getElementById('positions-tbody');
    if (!positions.length) {
        tb.innerHTML = `<tr><td colspan="11" class="muted">暂无持仓中的期现对冲头寸；可在作战大盘点击“注入高资金费率”自动开仓测试。</td></tr>`;
        return;
    }
    tb.innerHTML = positions.map(p => {
        const dist = Number(p.distance_to_liq_pct);
        const distCls = dist < 18 ? 'neg' : (dist < 25 ? 'warn-text' : 'pos');
        const pnl = Number(p.net_pnl_usd);
        return `<tr>
            <td class="mono"><strong>${p.exchange.toUpperCase()} ${p.symbol}</strong> (${p.funding_interval_hours}h)</td>
            <td><span class="tag ${p.status === 'open' ? 'tag-positive' : ''}">${p.status}</span></td>
            <td class="num">${p.base_qty} ($${fmtNum(p.notional_usd, 0)})</td>
            <td class="num">${p.leverage}x / ${p.margin_ratio_pct}%</td>
            <td class="num ${distCls}">${p.distance_to_liq_pct}%</td>
            <td>${renderAdlLights(p.adl_lights || 2)}</td>
            <td class="num">${p.breakeven_days} d</td>
            <td class="num pos">${p.current_apr_pct}%</td>
            <td class="num pos">+$${fmtNum(p.accrued_funding_usd, 4)}</td>
            <td class="num ${pnl >= 0 ? 'pos' : 'neg'}">${pnl >= 0 ? '+' : ''}$${fmtNum(pnl, 4)}</td>
            <td>${p.status === 'open' ? `<button class="btn btn-xs btn-danger" onclick="closePosition('${p.id}')">双腿平仓</button>` : '<span class="muted">已平仓</span>'}</td>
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
        <td><span class="tag ${d.sweepable ? 'tag-positive' : ''}">${d.sweepable ? 'READY' : 'ACCUMULATING'}</span></td>
    </tr>`).join('') : `<tr><td colspan="5" class="muted">当前无残余碎股尾差 (开启平台币抵扣或未产生精度零头)</td></tr>`;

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
        return `<tr>
            <td class="mono muted">${fmtTime(e.timestamp_ms)}</td>
            <td><span class="tag">${e.strategy}</span></td>
            <td><span class="tag ${stCls}">${e.status}</span></td>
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
        { label: '+ 跨所/三角毛价差收益', val: wf.gross_spread_usd, cls: 'pos' },
        { label: '+ 永续资金费率累计收息', val: wf.funding_income_usd, cls: 'pos' },
        { label: '+ Maker 挂单负费率返佣', val: wf.maker_rebates_usd, cls: 'pos' },
        { label: '+ 期现基差回归盈亏', val: wf.basis_convergence_usd, cls: 'cyan-text' },
        { label: '- Taker 交易手续费支出', val: -Math.abs(Number(wf.taker_fees_usd)), cls: 'neg' },
        { label: '- 盘口冲击与执行滑点损耗', val: -Math.abs(Number(wf.slippage_cost_usd)), cls: 'neg' },
        { label: '- 单腿异常应急回滚摩擦', val: -Math.abs(Number(wf.rollback_friction_usd)), cls: 'warn-text' },
        { label: '= 最终已实现净收益 (Net PnL)', val: wf.net_realized_pnl_usd, cls: Number(wf.net_realized_pnl_usd) >= 0 ? 'pos' : 'neg' }
    ];
    document.getElementById('waterfall-cards').innerHTML = items.map(it => {
        const v = Number(it.val || 0);
        return `<div class="wf-item">
            <div class="kpi-label">${it.label}</div>
            <div class="kpi-value ${it.cls}">${v >= 0 ? '+' : ''}$${fmtNum(v, 4)}</div>
        </div>`;
    }).join('');

    const rows = [];
    Object.entries(wf.by_strategy || {}).forEach(([k, v]) => rows.push(['策略 (Strategy)', k, v]));
    Object.entries(wf.by_symbol || {}).forEach(([k, v]) => rows.push(['币对 (Symbol)', k, v]));
    Object.entries(wf.by_exchange || {}).forEach(([k, v]) => rows.push(['交易所 (Venue)', k, v]));
    document.getElementById('attribution-tbody').innerHTML = rows.length ? rows.map(([dim, name, v]) => {
        const n = Number(v);
        return `<tr><td>${dim}</td><td class="mono"><strong>${name}</strong></td><td class="num ${n >= 0 ? 'pos' : 'neg'}">${n >= 0 ? '+' : ''}$${fmtNum(n, 4)}</td></tr>`;
    }).join('') : `<tr><td colspan="3" class="muted">等待成交产生多维归因数据...</td></tr>`;

    document.getElementById('decay-tbody').innerHTML = (decay.recent_samples || []).map(s => `<tr>
        <td class="mono">${s.route_key}</td>
        <td class="num pos">+${s.initial_net_edge_bps} bps</td>
        <td class="num">${s.edge_after_50ms_bps} bps</td>
        <td class="num muted">${s.edge_after_150ms_bps} bps</td>
        <td><span class="tag ${s.survived_50ms ? 'tag-positive' : 'tag-negative'}">${s.survived_50ms ? 'SURVIVED' : 'DECAYED'}</span></td>
    </tr>`).join('') || `<tr><td colspan="5" class="muted">信号触发后将自动在后台 50ms/150ms 实测盘口残余价差...</td></tr>`;
}

function renderShieldsAndAlerts(rk, alerts) {
    const shields = [
        {
            title: 'Shield 1 · 暂停充提假价差陷阱护盾',
            status: 'ACTIVE',
            cls: 'tag-positive',
            desc: `自动拦截超过 ${rk.master_ceiling.max_rational_spread_bps} bps 的异常失真价差或充提暂停币对，杜绝单机孤岛搬砖被套。`
        },
        {
            title: 'Shield 2 · 稳定币汇率脱锚熔断护盾',
            status: rk.stablecoin_peg_healthy ? 'HEALTHY' : 'TRIPPED',
            cls: rk.stablecoin_peg_healthy ? 'tag-positive' : 'tag-negative',
            desc: `实时监控 USDC=${rk.usdc_usdt_peg} / FDUSD=${rk.fdusd_usdt_peg}，偏离 > ${rk.master_ceiling.max_stablecoin_depeg_bps} bps 秒级停机。`
        },
        {
            title: 'Shield 3 · 剧烈波动毒性撤单护盾',
            status: 'GUARDING',
            cls: 'tag-positive',
            desc: `当前波动率速度 ${rk.current_volatility_bps_per_sec} bps/s (上限 ${rk.master_ceiling.max_volatility_bps_per_sec} bps/s)，插针瞬间主动撤销挂单。`
        },
        {
            title: 'Shield 4 · 单交易所故障隔离舱',
            status: (rk.isolated_venues || []).length ? `ISOLATED: ${rk.isolated_venues.join(',')}` : 'ALL HEALTHY',
            cls: (rk.isolated_venues || []).length ? 'tag-warning' : 'tag-positive',
            desc: '单所 API 异常或高延迟时仅隔离故障交易所，其余健康交易所继续无缝套利。'
        },
        {
            title: 'Shield 5 · 永续强平距离自动减仓护盾',
            status: 'MONITORING (<15%)',
            cls: 'tag-positive',
            desc: '单边急涨导致空头距强平价 < 15% 时自动执行双腿同步减仓，彻底消除交易所强平穿仓。'
        },
        {
            title: 'Shield 6 · 跨链在途资金净值保护',
            status: 'PROTECTED NAV',
            cls: 'tag-cyan',
            desc: '跨所提币在途资金自动计入受保护总净值，绝不因链上确认延迟误触日回撤止损熔断。'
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
    </tr>`).join('') || `<tr><td colspan="4" class="muted">暂无风控拦截事件</td></tr>`;

    document.getElementById('alerts-tbody').innerHTML = (alerts || []).slice(0, 15).map(a => `<tr>
        <td class="mono muted">${fmtTime(a.timestamp_ms)}</td>
        <td><span class="tag ${a.severity === 'critical' ? 'tag-negative' : 'tag-warning'}">${a.severity}</span></td>
        <td><strong>${a.title}</strong></td>
        <td class="muted">${a.message}</td>
    </tr>`).join('') || `<tr><td colspan="4" class="muted">暂无未处理告警</td></tr>`;
}

// --- Admin Portal Renderers ---

function renderAccountsTable(accounts) {
    document.getElementById('accounts-tbody').innerHTML = accounts.map(a => `<tr>
        <td class="mono cyan-text"><strong>${a.account_id}</strong></td>
        <td>${a.label} <span class="tag">${a.exchange}</span></td>
        <td><span class="tag">${a.environment}</span></td>
        <td><span class="tag ${a.margin_mode === 'unified_trading_account' ? 'tag-cyan' : ''}">${a.margin_mode === 'unified_trading_account' ? 'UTA 统一账户' : '经典分仓'}</span></td>
        <td>${a.vip_tier} · ${a.platform_token_fee_discount ? '<span class="pos">平台币抵扣</span>' : '<span class="warn-text">Base扣费补齐</span>'}</td>
        <td class="num">${a.spot_maker_bps} / ${a.spot_taker_bps} bps</td>
        <td class="num">${a.perp_maker_bps} / ${a.perp_taker_bps} bps</td>
        <td class="mono">${a.last_health_status} (${a.clock_offset_ms}ms)</td>
        <td><button class="btn btn-xs" onclick="diagnoseAccount('${a.account_id}')">NTP/RTT 诊断</button></td>
    </tr>`).join('');
}

function renderRulesTable(rules) {
    document.getElementById('rules-tbody').innerHTML = rules.map(r => `<tr>
        <td class="mono"><strong>${r.symbol}</strong></td>
        <td><span class="tag ${r.enabled ? 'tag-positive' : ''}">${r.enabled ? 'ENABLED' : 'PRUNED'}</span></td>
        <td><span class="tag">${r.category_tag}</span></td>
        <td class="mono">${r.spot_account_ids.join(', ')}</td>
        <td class="mono muted">${r.perp_account_ids.join(', ') || '--'}</td>
        <td><span class="tag tag-cyan">${r.depth_tier_override || 'DEFAULT'}</span></td>
        <td class="num">${r.min_net_spread_bps_override ?? 'Global'}</td>
        <td class="num">$${r.max_order_usd_override ?? 'Global'}</td>
        <td class="mono neg">${(r.blocked_directions || []).join(', ') || 'None'}</td>
        <td><button class="btn btn-xs" onclick="quickToggleRule('${r.symbol}', ${!r.enabled})">${r.enabled ? '停用退订' : '启用订阅'}</button></td>
    </tr>`).join('');
}

function renderSubscriptionTopics(sub) {
    document.getElementById('sub-topics-tbody').innerHTML = (sub.active_topics || []).map(t => `<tr>
        <td>${t.exchange.toUpperCase()}</td>
        <td class="mono"><strong>${t.symbol}</strong></td>
        <td><span class="tag">${t.instrument}</span></td>
        <td><span class="tag tag-cyan">${t.depth_tier}</span></td>
        <td class="mono pos">${t.native_channel}</td>
    </tr>`).join('');
}

function renderAdminInstances(instances) {
    document.getElementById('adm-instances-tbody').innerHTML = instances.map(i => {
        const nextStage = i.stage === 'shadow_paper' ? 'canary_live' : (i.stage === 'canary_live' ? 'production_live' : 'shadow_paper');
        const btnTxt = i.stage === 'shadow_paper' ? '晋升 Canary ($250)' : (i.stage === 'canary_live' ? '晋升正式实盘' : '切回影子跟盘');
        return `<tr>
            <td><strong>${i.name}</strong><div class="mono muted">${i.instance_id}</div></td>
            <td><span class="tag">${i.archetype}</span></td>
            <td><span class="tag ${i.stage === 'production_live' ? 'tag-positive' : 'tag-cyan'}">${i.stage}</span></td>
            <td class="mono">${i.symbols.join(', ')}</td>
            <td><span class="tag">${i.depth_tier}</span></td>
            <td class="num">$${i.order_notional_usd}</td>
            <td class="num pos">${i.alpha_decay_50ms_survival_pct}%</td>
            <td class="num">$${fmtNum(i.realized_pnl_usd, 4)}</td>
            <td><button class="btn btn-xs btn-admin" onclick="promoteInstance('${i.instance_id}', '${nextStage}')">${btnTxt}</button></td>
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
        <td class="mono"><strong>${t.asset}</strong> · <span class="tag tag-cyan">${t.chain}</span></td>
        <td>${t.from_exchange.toUpperCase()} → ${t.to_exchange.toUpperCase()}</td>
        <td class="num">${t.amount}</td>
        <td class="num muted">${t.chain_fee}</td>
        <td class="num pos">${t.net_arrival_amount} ($${fmtNum(t.usd_value, 2)})</td>
        <td><span class="tag ${t.status === 'in_flight' ? 'tag-warning' : 'tag-positive'}">${t.status}</span></td>
        <td>${t.status === 'in_flight' ? `<button class="btn btn-xs btn-success" onclick="settleTransfer('${t.transfer_id}')">确认链上到账</button>` : '<span class="muted">已入账</span>'}</td>
    </tr>`).join('') || `<tr><td colspan="8" class="muted">当前无跨链在途资金；可在右上角发起跨链在途保护划转测试。</td></tr>`;
}

async function refreshAdminExtras() {
    try {
        const [catRes, instRes, verRes, usrRes, audRes] = await Promise.all([
            apiFetch('/api/admin/catalog'),
            apiFetch('/api/admin/instances'),
            apiFetch('/api/admin/config/versions'),
            apiFetch('/api/admin/users'),
            apiFetch('/api/admin/audit-logs')
        ]);

        catalogSpecsCache = catRes.specs || [];
        document.getElementById('catalog-tbody').innerHTML = catalogSpecsCache.slice(0, 36).map(s => {
            const healthy = s.deposit_enabled && s.withdraw_enabled;
            return `<tr>
                <td class="mono"><strong>${s.symbol}</strong></td>
                <td>${s.exchange.toUpperCase()}</td>
                <td><span class="tag">${s.instrument}</span></td>
                <td class="num">${s.price_tick}</td>
                <td class="num">${s.qty_step}</td>
                <td class="num cyan-text">${s.contract_multiplier}</td>
                <td class="num">$${s.min_notional_usd}</td>
                <td class="num">${s.funding_interval_hours}h</td>
                <td><span class="tag ${healthy ? 'tag-positive' : 'tag-negative'}">${healthy ? 'DEPOSIT/WD OPEN' : 'WALLET SUSPENDED'}</span></td>
                <td><button class="btn btn-xs" onclick="toggleWalletHealth('${s.exchange}', '${s.symbol}', ${!healthy})">${healthy ? '模拟暂停充提' : '恢复钱包开放'}</button></td>
            </tr>`;
        }).join('');

        presetsCache = instRes.presets || [];
        document.getElementById('presets-grid').innerHTML = presetsCache.map(p => `<div class="preset-card">
            <div>
                <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:6px;">
                    <strong>${currentLang === 'en' ? p.title_en : p.title_zh}</strong>
                    <span class="tag tag-cyan">${p.recommended_depth}</span>
                </div>
                <div class="muted">${currentLang === 'en' ? p.description_en : p.description_zh}</div>
            </div>
            <div style="display:flex;justify-content:space-between;align-items:center;">
                <span class="mono muted">门槛: ${p.min_net_spread_bps} bps · 单笔: $${p.default_notional_usd}</span>
                <button class="btn btn-xs btn-admin" onclick="instantiatePreset('${p.template_id}')">一键挂载影子跟盘</button>
            </div>
        </div>`).join('');

        document.getElementById('versions-tbody').innerHTML = (verRes.versions || []).map(v => `<tr>
            <td class="mono cyan-text"><strong>v${v.version}</strong></td>
            <td class="mono muted">${fmtTime(v.timestamp_ms)}</td>
            <td class="mono">${v.actor}</td>
            <td>${v.note}</td>
            <td><button class="btn btn-xs" onclick="rollbackConfig(${v.version})">一键回滚至此版</button></td>
        </tr>`).join('');

        document.getElementById('users-tbody').innerHTML = (usrRes.users || []).map(u => `<tr>
            <td class="mono"><strong>${u.username}</strong></td>
            <td>${u.display_name}</td>
            <td><span class="tag tag-cyan">${u.role}</span></td>
            <td><span class="tag tag-positive">${u.enabled ? 'ACTIVE' : 'DISABLED'}</span></td>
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
        console.warn('Admin extras refresh:', err.message);
    }
}

// --- Action Handlers ---

async function togglePause() {
    try {
        const next = !(latestState?.stats?.engine_paused);
        const r = await apiFetch('/api/control/pause', { method: 'POST', body: JSON.stringify({ paused: next }) });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function tripCircuitBreaker() {
    try {
        const r = await apiFetch('/api/control/circuit-breaker', {
            method: 'POST',
            body: JSON.stringify({ action: 'trip', reason: 'Operator manual kill-switch' })
        });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function resetCircuitBreaker() {
    try {
        const r = await apiFetch('/api/control/circuit-breaker', {
            method: 'POST',
            body: JSON.stringify({ action: 'reset' })
        });
        showToast(r.message);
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
        showToast(`已归集 ${r.swept_count} 项碎股，回收 +$${r.recovered_usd} USDT`);
    } catch (e) { showToast(e.message, true); }
}

async function toggleVenueIsolation(exchange) {
    try {
        const cur = (latestState?.risk?.isolated_venues || []).includes(exchange);
        await apiFetch('/api/admin/risk/isolate-venue', {
            method: 'POST',
            body: JSON.stringify({ exchange, isolated: !cur })
        });
        showToast(`${exchange.toUpperCase()} 单所故障隔离状态已切换为: ${!cur}`);
    } catch (e) { showToast(e.message, true); }
}

async function ackAllAlerts() {
    try {
        const r = await apiFetch('/api/admin/alerts/ack', { method: 'POST' });
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function instantiatePreset(tplId) {
    try {
        const r = await apiFetch(`/api/admin/presets/${tplId}/instantiate`, {
            method: 'POST',
            body: JSON.stringify({ stage: 'shadow_paper' })
        });
        showToast(`已挂载策略实例 ${r.instance.instance_id} 进入 ShadowPaper 影子跟盘!`);
        switchView('adm-instances');
    } catch (e) { showToast(e.message, true); }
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
        showToast(r.message);
    } catch (e) { showToast(e.message, true); }
}

async function diagnoseAccount(accountId) {
    try {
        const r = await apiFetch(`/api/admin/accounts/${accountId}/diagnostics`, { method: 'POST' });
        showToast(`${accountId}: RTT=${r.report.rtt_ms}ms, 时钟偏移=${r.report.server_clock_offset_ms}ms`);
    } catch (e) { showToast(e.message, true); }
}

async function syncLiveCatalog() {
    try {
        const r = await apiFetch('/api/admin/catalog/sync', { method: 'POST' });
        showToast(r.message);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function toggleWalletHealth(exchange, symbol, open) {
    try {
        const r = await apiFetch('/api/admin/catalog/wallet-status', {
            method: 'POST',
            body: JSON.stringify({ exchange, symbol_or_asset: symbol, deposit_enabled: open, withdraw_enabled: open })
        });
        showToast(r.message);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function saveRoutingRule() {
    try {
        const splitList = id => document.getElementById(id).value.split(',').map(s => s.trim()).filter(Boolean);
        const payload = {
            symbol: document.getElementById('rule-sym').value.trim().toUpperCase(),
            enabled: document.getElementById('rule-enabled').value === 'true',
            category_tag: document.getElementById('rule-cat').value.trim(),
            spot_account_ids: splitList('rule-spot-accs'),
            perp_account_ids: splitList('rule-perp-accs'),
            blocked_directions: splitList('rule-blocked'),
            depth_tier_override: document.getElementById('rule-depth').value,
            min_net_spread_bps_override: document.getElementById('rule-spread').value,
            max_order_usd_override: document.getElementById('rule-maxusd').value,
            slippage_bps_override: "1.5"
        };
        const r = await apiFetch('/api/admin/rules', { method: 'PUT', body: JSON.stringify(payload) });
        showToast(`规则已保存! WS 订阅变更: +${r.topics_added} / -${r.topics_removed} topics`);
    } catch (e) { showToast(e.message, true); }
}

async function quickToggleRule(symbol, enabled) {
    const existing = (latestState?.rules || []).find(r => r.symbol === symbol);
    if (!existing) return;
    try {
        const next = Object.assign({}, existing, { enabled });
        const r = await apiFetch('/api/admin/rules', { method: 'PUT', body: JSON.stringify(next) });
        showToast(`${symbol} 已${enabled ? '启用订阅' : '停用并退订释放带宽'} (WS +${r.topics_added} / -${r.topics_removed})`);
    } catch (e) { showToast(e.message, true); }
}

async function saveSubscriptionGovernor() {
    try {
        const payload = {
            default_depth_tier: document.getElementById('sub-tier').value,
            default_push_speed: document.getElementById('sub-speed').value,
            max_streams_per_ws_shard: Number(document.getElementById('sub-shard-max').value),
            subscribe_batch_size: Number(document.getElementById('sub-batch-sz').value),
            subscribe_batch_interval_ms: Number(document.getElementById('sub-batch-ms').value),
            auto_prune_unused_topics: true
        };
        const r = await apiFetch('/api/admin/subscriptions/config', { method: 'PUT', body: JSON.stringify(payload) });
        showToast(`订阅治理已热生效: 共 ${r.subscriptions.total_ws_shards} 个 WS 分片，节省带宽 ${r.subscriptions.bandwidth_saved_pct}%`);
    } catch (e) { showToast(e.message, true); }
}

async function promoteInstance(instanceId, nextStage) {
    const existing = (latestState?.instances || []).find(i => i.instance_id === instanceId);
    if (!existing) return;
    try {
        const updated = Object.assign({}, existing, { stage: nextStage });
        await apiFetch('/api/admin/instances', { method: 'PUT', body: JSON.stringify(updated) });
        showToast(`实例 ${instanceId} 已切换至阶段: ${nextStage}`);
    } catch (e) { showToast(e.message, true); }
}

async function syncMacroHedge() {
    try {
        const r = await apiFetch('/api/admin/treasury/macro-hedge/sync', { method: 'POST' });
        showToast(`宏观底仓对冲已同步: 覆盖率 ${r.macro_hedge.overall_coverage_pct}% ($${r.macro_hedge.total_hedged_usd})`);
    } catch (e) { showToast(e.message, true); }
}

async function clearMacroHedge() {
    try {
        await apiFetch('/api/admin/treasury/macro-hedge', { method: 'DELETE' });
        showToast('已解除宏观现货底仓永续空头对冲');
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
        showToast(`已走最优链 [${r.transfer.chain}] 划出! 受保护总净值回撤=$${r.protected_nav_drawdown_usd} (未误触熔断)`);
    } catch (e) { showToast(e.message, true); }
}

async function settleTransfer(id) {
    try {
        const r = await apiFetch(`/api/admin/treasury/transfer/${id}/settle`, { method: 'POST' });
        showToast(`跨链资金已确认到账 ${r.transfer.to_exchange.toUpperCase()}: +${r.transfer.net_arrival_amount} ${r.transfer.asset}`);
    } catch (e) { showToast(e.message, true); }
}

async function runLedgerReconcile() {
    try {
        const r = await apiFetch('/api/admin/treasury/reconcile', { method: 'POST' });
        showToast(`三所账本一致性对账完成: ${r.reconciliation.status} (最大偏差 $${r.reconciliation.max_drift_usd})`);
    } catch (e) { showToast(e.message, true); }
}

async function executeBacktest() {
    try {
        const payload = {
            symbol: document.getElementById('bt-sym').value.trim().toUpperCase(),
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
            `<span class="pos">回测完成 (${b.ticks_replayed} ticks @ ${b.network_latency_ms}ms RTT)</span> · ` +
            `信号总数: ${b.total_signals} · 成交: ${b.executed_trades} · 延迟衰减踏空拦截: ${b.missed_by_latency_decay} · ` +
            `胜率: <strong>${b.win_rate_pct}%</strong> · 夏普: <strong>${b.sharpe_ratio}</strong> · ` +
            `净收益: <strong class="${Number(b.net_pnl_usd) >= 0 ? 'pos' : 'neg'}">$${b.net_pnl_usd} (${b.return_pct}%)</strong> · 最大回撤: $${b.max_drawdown_usd}`;
        showToast('事件驱动延迟衰减回测完成');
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
        showToast('风控总监最高硬顶与黑天鹅阈值已更新');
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
        const r = await apiFetch('/api/admin/config/risk', { method: 'PUT', body: JSON.stringify(payload) });
        showToast(r.message);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function rollbackConfig(ver) {
    try {
        const r = await apiFetch(`/api/admin/config/rollback/${ver}`, { method: 'POST' });
        showToast(`已成功回滚至历史配置 v${ver} (生成新快照 v${r.version})`);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

async function resetFactoryDefaults() {
    try {
        const r = await apiFetch('/api/admin/config/reset', { method: 'POST' });
        showToast(r.message);
        refreshAdminExtras();
    } catch (e) { showToast(e.message, true); }
}

function connectWebSocket() {
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${proto}//${window.location.host}/ws`);
    const badge = document.getElementById('badge-ws');

    ws.onopen = () => {
        badge.className = 'tag tag-positive';
        badge.innerHTML = '<span class="dot"></span>WS LIVE';
    };
    ws.onmessage = ev => {
        try {
            const payload = JSON.parse(ev.data);
            renderDashboard(payload);
        } catch (_) {}
    };
    ws.onclose = () => {
        badge.className = 'tag tag-warning';
        badge.innerHTML = '<span class="dot warn"></span>RECONNECTING';
        setTimeout(connectWebSocket, 1500);
    };
}

window.addEventListener('DOMContentLoaded', async () => {
    const roleSel = document.getElementById('rbac-role-select');
    if (roleSel) roleSel.value = simulatedRole;
    applyLanguage();
    switchPortal(currentPortal);

    try {
        const init = await apiFetch('/api/state');
        renderDashboard(init);
    } catch (_) {}

    connectWebSocket();
});
