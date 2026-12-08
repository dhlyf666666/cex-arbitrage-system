(function () {
    'use strict';

    const I18N = {
        zh: {
            grp_trading: '交易与头寸工作台',
            grp_admin: '策略管控与网关运维',
            nav_exec: '套利执行总览',
            nav_depth: 'L2 深度与价差台',
            nav_pos: '期现持仓与跨所平衡',
            nav_strat: '策略引擎参数中心',
            nav_risk: '风控合规与告警网关',
            nav_gw: '交易所网关与运维',
            pause_engine: '暂停派单',
            resume_engine: '恢复派单',
            engage_kill: '紧急熔断',
            reset_cb: '解除熔断',
            kpi_pnl: '净已实现收益 (Net PnL)',
            kpi_win: '胜率与盈亏比 (Win / PF)',
            kpi_dd: '最大回撤 / 日止损线',
            kpi_eff: '价差捕获效率 (Capture)',
            kpi_lat: '双腿派单耗时 (Latency)',
            kpi_guard: '风控状态与期现敞口',
            panel_pnl: '累计净值曲线与动态回撤监控 (USD)',
            panel_scanner: '实时多策略可执行机会队列 (L2 VWAP)',
            panel_blotter: '多腿原子成交与单腿异常回滚台账 (SQLite Blotter)',
            depth_header: '多交易所 5 档 L2 深度阶梯与大单 VWAP 冲击测算',
            matrix_title: '3×3 跨所扣费后净可执行价差矩阵 (Post-Fee Net bps)',
            funding_matrix_title: '永续合约资金费率与期现基差全景',
            pos_lifecycle_title: '期现套利活跃对冲持仓生命周期管理 (Spot Long + Perp Short)',
            btn_settle_funding: '立即结算一次 8h 资金费收益',
            skew_title: '跨交易所资产分布偏斜度监控 (Inventory Skew)',
            rebal_plan_title: '自动再平衡划转建议与账户资金明细',
            export_csv: '导出 CSV'
        },
        en: {
            grp_trading: 'TRADING & POSITIONS',
            grp_admin: 'CONTROL PLANE & OPS',
            nav_exec: 'Execution Desk',
            nav_depth: 'L2 Depth & Spread Matrix',
            nav_pos: 'Hedged Positions & Skew',
            nav_strat: 'Strategy Engine Config',
            nav_risk: 'Risk Guard & Webhooks',
            nav_gw: 'Gateways, DB & Sandbox',
            pause_engine: 'Pause Dispatch',
            resume_engine: 'Resume Dispatch',
            engage_kill: 'Kill-Switch',
            reset_cb: 'Reset Breaker',
            kpi_pnl: 'Net Realized PnL',
            kpi_win: 'Win Rate & Profit Factor',
            kpi_dd: 'Max Drawdown / Daily Stop',
            kpi_eff: 'Edge Capture Efficiency',
            kpi_lat: 'Dual-Leg Dispatch Latency',
            kpi_guard: 'Risk Guard & Open Hedges',
            panel_pnl: 'Cumulative Equity Curve & Drawdown Monitor (USD)',
            panel_scanner: 'Live Multi-Strategy Executable Queue (L2 VWAP)',
            panel_blotter: 'Atomic Multi-Leg Execution & Rollback Blotter (SQLite)',
            depth_header: 'Multi-Venue 5-Level L2 Depth Ladder & VWAP Impact Calculator',
            matrix_title: '3×3 Post-Fee Net Executable Spread Matrix (bps)',
            funding_matrix_title: 'Perpetual Swap Funding Rates & Basis Monitor',
            pos_lifecycle_title: 'Active Spot-Perp Hedged Positions Lifecycle (Long Spot + Short Perp)',
            btn_settle_funding: 'Settle 8h Funding Cycle Now',
            skew_title: 'Cross-Exchange Inventory Skew Monitor',
            rebal_plan_title: 'Automated Rebalance Plans & Venue Balances',
            export_csv: 'Export CSV'
        }
    };

    let lang = localStorage.getItem('arb_lang') || 'zh';
    let adminToken = sessionStorage.getItem('arb_admin_token') || '';
    let latestState = null;
    let loadedConfig = null;
    let editingCycles = [];
    let toastTimer = null;

    const el = (id) => document.getElementById(id);
    const t = (k) => (I18N[lang] && I18N[lang][k]) || k;

    function fmtNum(v, d = 2) {
        return Number(v || 0).toLocaleString('en-US', {
            minimumFractionDigits: d,
            maximumFractionDigits: d
        });
    }

    function fmtPx(v) {
        const n = Number(v || 0);
        if (n >= 1000) return fmtNum(n, 2);
        if (n >= 1) return fmtNum(n, 4);
        return fmtNum(n, 6);
    }

    function fmtTime(ms) {
        return new Date(ms).toTimeString().split(' ')[0];
    }

    function parseCsv(raw) {
        return String(raw || '').split(',').map((s) => s.trim().toUpperCase()).filter(Boolean);
    }

    function showToast(msg, ok = true) {
        const box = el('toast-box');
        box.textContent = msg;
        box.className = `toast visible ${ok ? 'ok' : 'err'}`;
        if (toastTimer) clearTimeout(toastTimer);
        toastTimer = setTimeout(() => box.classList.remove('visible'), 3500);
    }

    function adminHeaders() {
        const h = { 'Content-Type': 'application/json' };
        if (adminToken) h['X-Admin-Token'] = adminToken;
        return h;
    }

    async function apiCall(method, url, bodyObj) {
        try {
            const opts = { method, headers: adminHeaders() };
            if (bodyObj !== undefined) opts.body = JSON.stringify(bodyObj);
            const res = await fetch(url, opts);
            const data = await res.json().catch(() => ({}));
            if (!res.ok || data.ok === false) {
                showToast(data.error || data.message || `HTTP ${res.status}`, false);
                return null;
            }
            if (data.message) showToast(data.message, true);
            return data;
        } catch (err) {
            showToast(`Network error: ${err.message}`, false);
            return null;
        }
    }

    function applyI18n() {
        document.querySelectorAll('[data-i18n]').forEach((node) => {
            const k = node.getAttribute('data-i18n');
            if (I18N[lang][k]) node.textContent = I18N[lang][k];
        });
        if (latestState) {
            el('btn-pause-toggle').textContent = latestState.stats.engine_paused ? t('resume_engine') : t('pause_engine');
        }
    }

    // Sidebar View Navigation
    document.querySelectorAll('.side-btn').forEach((btn) => {
        btn.addEventListener('click', () => {
            document.querySelectorAll('.side-btn').forEach((b) => b.classList.remove('active'));
            document.querySelectorAll('.view-pane').forEach((p) => p.classList.remove('active'));
            btn.classList.add('active');
            const viewId = btn.getAttribute('data-view');
            el(viewId).classList.add('active');
            if (['view-strategies', 'view-risk', 'view-gateways'].includes(viewId)) {
                loadAdminBackendData();
            }
        });
    });

    el('btn-lang-switch').addEventListener('click', () => {
        lang = lang === 'zh' ? 'en' : 'zh';
        localStorage.setItem('arb_lang', lang);
        applyI18n();
    });

    function connectWs() {
        const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
        const ws = new WebSocket(`${proto}//${window.location.host}/ws`);
        ws.onmessage = (ev) => {
            try { renderState(JSON.parse(ev.data)); } catch (e) { console.error(e); }
        };
        ws.onclose = () => setTimeout(connectWs, 1500);
    }

    function vwapBuyQuote(asks, targetQuote) {
        let rem = targetQuote, base = 0;
        for (const lvl of asks) {
            const p = Number(lvl.price), q = Number(lvl.quantity);
            if (p <= 0 || q <= 0) continue;
            const takeQ = Math.min(rem, p * q);
            base += takeQ / p;
            rem -= takeQ;
            if (rem <= 1e-6) break;
        }
        return rem > 1e-3 || base <= 0 ? null : { avg: targetQuote / base, base };
    }

    function vwapSellBase(bids, targetBase) {
        let rem = targetBase, quote = 0;
        for (const lvl of bids) {
            const p = Number(lvl.price), q = Number(lvl.quantity);
            if (p <= 0 || q <= 0) continue;
            const takeB = Math.min(rem, q);
            quote += takeB * p;
            rem -= takeB;
            if (rem <= 1e-8) break;
        }
        return rem > 1e-6 || targetBase <= 0 ? null : { avg: quote / targetBase, quote };
    }

    function renderState(state) {
        latestState = state;
        const { stats, risk, venue_health, inventory_skew, positions, alerts, books, funding, wallets, recent_opportunities, recent_executions, pnl_curve } = state;

        // Top Venue Health Strip
        el('venue-health-strip').innerHTML = (venue_health || []).map((vh) => {
            const isLive = vh.status === 'LIVE_WS';
            const isSim = vh.status === 'FALLBACK_SIM';
            const dotCls = !vh.enabled ? 'off' : isLive ? '' : 'warn';
            const ageStr = vh.last_message_age_ms != null ? `${vh.last_message_age_ms}ms` : '—';
            return `<span class="tag ${isLive ? 'tag-positive' : isSim ? 'tag-warning' : ''}">
                <span class="dot ${dotCls}"></span>
                ${vh.exchange.toUpperCase()}: ${vh.status} (${ageStr})
            </span>`;
        }).join('');

        el('exec-mode-tag').textContent = stats.execution_mode === 'live' ? 'LIVE EXEC' : 'PAPER';
        el('exec-mode-tag').className = stats.execution_mode === 'live' ? 'tag tag-warning' : 'tag tag-cyan';
        el('feed-mode-tag').textContent = String(stats.feed_mode).toUpperCase();
        el('footer-cfg').textContent = `Config Version: v${stats.config_version}`;
        el('footer-uptime').textContent = `Uptime: ${stats.uptime_secs}s | Ticks: ${Number(stats.market_updates_total).toLocaleString()}`;

        // Nav badges
        el('badge-execs').textContent = stats.trades_filled + stats.trades_rolled_back;
        el('badge-positions').textContent = stats.open_positions_count || 0;
        const unack = stats.unacknowledged_alerts_count || 0;
        const alertBadge = el('badge-alerts');
        alertBadge.textContent = unack;
        alertBadge.className = unack > 0 ? 'nav-count alert' : 'nav-count';

        el('btn-pause-toggle').textContent = stats.engine_paused ? t('resume_engine') : t('pause_engine');

        const killBtn = el('btn-kill-switch');
        const banner = el('risk-alert-banner');
        if (risk.circuit_breaker_active) {
            banner.classList.add('visible');
            el('risk-alert-message').textContent = `Circuit Breaker Tripped: ${risk.circuit_breaker_reason || 'Halted'}`;
            killBtn.textContent = t('reset_cb');
            killBtn.className = 'btn btn-xs btn-warning';
            el('kpi-risk-state').textContent = 'HALTED';
            el('kpi-risk-state').className = 'kpi-value text-neg';
        } else {
            banner.classList.remove('visible');
            killBtn.textContent = t('engage_kill');
            killBtn.className = 'btn btn-xs btn-danger';
            el('kpi-risk-state').textContent = stats.engine_paused ? 'PAUSED' : 'ARMED';
            el('kpi-risk-state').className = stats.engine_paused ? 'kpi-value text-warn' : 'kpi-value text-pos';
        }

        // KPIs
        const pnl = Number(stats.cumulative_pnl_usd || 0);
        el('kpi-pnl').textContent = `${pnl >= 0 ? '+' : '-'}$${fmtNum(Math.abs(pnl), 4)}`;
        el('kpi-pnl').className = `kpi-value ${pnl > 0 ? 'text-pos' : pnl < 0 ? 'text-neg' : ''}`;
        el('kpi-fees').textContent = `Fees: $${fmtNum(stats.cumulative_fees_usd, 4)}`;
        el('kpi-winrate').textContent = `${Number(stats.win_rate_pct || 0).toFixed(1)}%`;
        el('kpi-pf').textContent = `Profit Factor: ${Number(stats.profit_factor || 0).toFixed(2)}`;
        el('kpi-dd').textContent = `$${fmtNum(stats.max_drawdown_usd, 2)}`;
        if (loadedConfig && loadedConfig.risk) {
            el('kpi-dd-limit').textContent = `Daily Stop: $${loadedConfig.risk.max_daily_drawdown_usd}`;
        }
        el('kpi-capture').textContent = `${Number(stats.edge_capture_ratio_pct || 100).toFixed(1)}%`;
        el('kpi-counts').textContent = `${stats.trades_filled} Filled / ${stats.trades_rolled_back} Unwind`;
        el('kpi-latency').textContent = `${stats.last_latency_us} us`;
        el('kpi-avg-latency').textContent = `Avg: ${stats.avg_latency_us} us`;
        el('kpi-hedges-sub').textContent = `${stats.open_positions_count} Open Hedges | ${risk.total_rejected_count} Blocks`;

        // Quick strategy pills
        const enSet = new Set(stats.enabled_strategies || []);
        [['quick-spatial', 'spatial', 'Spatial'], ['quick-funding', 'funding_rate', 'Funding'], ['quick-triangular', 'triangular', 'Triangular']]
            .forEach(([id, key, label]) => {
                const on = enSet.has(key);
                const b = el(id);
                b.textContent = `${label}: ${on ? 'ON' : 'OFF'}`;
                b.className = `btn btn-xs ${on ? 'btn-success' : ''}`;
            });

        renderPnlChart(pnl_curve || []);
        renderOpportunities(recent_opportunities || [], stats.opportunities_detected);
        renderBlotter(recent_executions || []);
        renderDepthDesk(books || [], funding || []);
        renderPositionsAndSkew(positions || [], inventory_skew, wallets || []);
        renderAlertsTable(alerts || []);
    }

    function renderPnlChart(points) {
        const svg = el('pnl-svg');
        const w = 620, h = 165, padX = 12, padY = 18;
        if (!points || points.length < 2) {
            svg.innerHTML = `<line x1="${padX}" y1="${h / 2}" x2="${w - padX}" y2="${h / 2}" stroke="hsl(218,15%,20%)" stroke-dasharray="4 4"/>
                <text x="${w / 2}" y="${h / 2 - 8}" fill="hsl(215,12%,47%)" font-size="11" font-family="JetBrains Mono" text-anchor="middle">Streaming live multi-venue L2 feeds — awaiting executed arbitrage fills</text>`;
            return;
        }
        const vals = points.map((p) => Number(p.cumulative_pnl_usd || 0));
        let minV = Math.min(0, ...vals), maxV = Math.max(0, ...vals);
        if (Math.abs(maxV - minV) < 0.01) { maxV += 1; minV -= 1; }
        const mapX = (i) => padX + (i / (vals.length - 1)) * (w - padX * 2);
        const mapY = (v) => padY + (1 - (v - minV) / (maxV - minV)) * (h - padY * 2);
        const zeroY = mapY(0);
        const coords = vals.map((v, i) => `${mapX(i).toFixed(1)},${mapY(v).toFixed(1)}`);
        const last = vals[vals.length - 1];
        const col = last >= 0 ? 'hsl(154,66%,46%)' : 'hsl(4,76%,58%)';
        const area = `${mapX(0).toFixed(1)},${zeroY.toFixed(1)} ${coords.join(' ')} ${mapX(vals.length - 1).toFixed(1)},${zeroY.toFixed(1)}`;
        svg.innerHTML = `
            <line x1="${padX}" y1="${zeroY.toFixed(1)}" x2="${w - padX}" y2="${zeroY.toFixed(1)}" stroke="hsl(218,15%,22%)" stroke-dasharray="3 3"/>
            <polygon points="${area}" fill="${last >= 0 ? 'hsla(154,66%,46%,0.13)' : 'hsla(4,76%,58%,0.13)'}"/>
            <polyline points="${coords.join(' ')}" fill="none" stroke="${col}" stroke-width="2" stroke-linejoin="round"/>
            <text x="${padX}" y="12" fill="hsl(214,14%,67%)" font-size="10.5" font-family="JetBrains Mono">Peak: $${maxV.toFixed(4)}</text>
            <text x="${padX}" y="${h - 4}" fill="hsl(215,12%,47%)" font-size="10.5" font-family="JetBrains Mono">Floor: $${minV.toFixed(4)}</text>`;
    }

    function renderOpportunities(opps, totalScanned) {
        el('signals-counter').textContent = `${totalScanned} signals`;
        if (!opps.length) return;
        el('tbody-opportunities').innerHTML = opps.slice(0, 14).map((o) => `<tr>
            <td class="mono text-muted">${fmtTime(o.detected_at_ms)}</td>
            <td><span class="tag tag-cyan">${o.strategy}</span></td>
            <td style="white-space:normal;max-width:270px;">${o.summary}</td>
            <td class="num-right text-pos">+${Number(o.net_edge_bps).toFixed(2)} bps</td>
        </tr>`).join('');
    }

    function renderBlotter(execs) {
        const stratF = el('filter-strategy').value;
        const statF = el('filter-status').value;
        const filtered = execs.filter((e) =>
            (stratF === 'all' || e.strategy === stratF) &&
            (statF === 'all' || e.status === statF)
        );
        if (!filtered.length) {
            el('tbody-executions').innerHTML = '<tr><td colspan="8" class="empty-row">No executions match current filter.</td></tr>';
            return;
        }
        el('tbody-executions').innerHTML = filtered.slice(0, 30).map((ex) => {
            const ok = ex.status === 'filled';
            const badge = ok ? '<span class="tag tag-positive">FILLED</span>' : '<span class="tag tag-warning">ROLLED BACK</span>';
            const legs = (ex.leg_results || []).map((l) => l.success
                ? `<span>✓ ${l.side.toUpperCase()} ${l.exchange.toUpperCase()} ${Number(l.filled_qty).toFixed(5)} ${l.symbol} (${l.instrument.toUpperCase()}) @ ${fmtPx(l.avg_fill_price)}</span>`
                : `<span class="text-neg">✗ ${l.side.toUpperCase()} ${l.exchange.toUpperCase()} ${l.symbol} REJECTED (${l.error || 'timeout'})</span>`
            );
            (ex.rollback_results || []).forEach((rb) => {
                legs.push(`<span class="text-warn">↺ EMERGENCY UNWIND: ${rb.side.toUpperCase()} ${rb.exchange.toUpperCase()} ${Number(rb.filled_qty).toFixed(5)} ${rb.symbol} @ ${fmtPx(rb.avg_fill_price)}</span>`);
            });
            const pnl = Number(ex.realized_pnl_usd || 0);
            return `<tr>
                <td class="mono text-muted">${fmtTime(ex.timestamp_ms)}</td>
                <td><span class="tag">${ex.strategy}</span></td>
                <td>${badge}</td>
                <td><div class="legs-inline">${legs.join('')}</div></td>
                <td class="num-right">$${fmtNum(ex.notional_usd, 2)}</td>
                <td class="num-right text-muted">$${fmtNum(ex.total_fees_usd, 4)}</td>
                <td class="num-right">${ex.total_latency_us} us</td>
                <td class="num-right ${pnl >= 0 ? 'text-pos' : 'text-neg'}">${pnl >= 0 ? '+' : '-'}$${fmtNum(Math.abs(pnl), 4)}</td>
            </tr>`;
        }).join('');
    }

    function renderDepthDesk(books, funding) {
        const sym = el('depth-symbol-select').value;
        const testUsd = Number(el('depth-size-select').value) || 2500;
        const spotMap = {};
        books.filter((b) => b.instrument === 'spot' && b.symbol === sym).forEach((b) => { spotMap[b.exchange] = b; });

        // 1. 3-Venue L2 Ladders
        el('l2-ladders-grid').innerHTML = ['binance', 'okx', 'bybit'].map((ex) => {
            const b = spotMap[ex];
            if (!b || !b.asks.length || !b.bids.length) {
                return `<section class="panel"><div class="panel-header"><span class="panel-title">${ex.toUpperCase()} L2</span></div><div class="empty-row">No active book</div></section>`;
            }
            const asks = b.asks.slice(0, 5).reverse();
            const bids = b.bids.slice(0, 5);
            const maxQ = Math.max(...b.asks.slice(0, 5).map((x) => Number(x.quantity)), ...bids.map((x) => Number(x.quantity)), 0.0001);
            const mid = (Number(b.asks[0].price) + Number(b.bids[0].price)) / 2;
            const spBps = ((Number(b.asks[0].price) - Number(b.bids[0].price)) / mid) * 10000;
            const quoteTest = sym.endsWith('USDT') ? testUsd : testUsd / 47500;
            const vBuy = vwapBuyQuote(b.asks, quoteTest);
            const impactBps = vBuy ? ((vBuy.avg - Number(b.asks[0].price)) / Number(b.asks[0].price)) * 10000 : 0;
            const isLive = b.source === 'live_ws';

            const askRows = asks.map((l) => {
                const pct = Math.min(100, (Number(l.quantity) / maxQ) * 100);
                return `<div class="depth-row"><span class="depth-bar ask" style="width:${pct}%"></span><span class="text-neg">${fmtPx(l.price)}</span><span class="num-right">${Number(l.quantity).toFixed(4)}</span><span class="num-right text-muted">${fmtNum(Number(l.price) * Number(l.quantity), 0)}</span></div>`;
            }).join('');
            const bidRows = bids.map((l) => {
                const pct = Math.min(100, (Number(l.quantity) / maxQ) * 100);
                return `<div class="depth-row"><span class="depth-bar bid" style="width:${pct}%"></span><span class="text-pos">${fmtPx(l.price)}</span><span class="num-right">${Number(l.quantity).toFixed(4)}</span><span class="num-right text-muted">${fmtNum(Number(l.price) * Number(l.quantity), 0)}</span></div>`;
            }).join('');

            return `<section class="panel">
                <div class="panel-header">
                    <span class="panel-title">${ex.toUpperCase()} · ${sym}</span>
                    <span class="tag ${isLive ? 'tag-positive' : 'tag-warning'}">${isLive ? 'LIVE WS' : 'HYBRID SIM'}</span>
                </div>
                <div class="depth-ladder">
                    <div class="depth-row text-muted" style="font-size:10px;"><span>PRICE</span><span class="num-right">SIZE</span><span class="num-right">QUOTE</span></div>
                    ${askRows}
                    <div class="depth-mid">Mid ${fmtPx(mid)} (${spBps.toFixed(2)} bps) · VWAP Impact +${impactBps.toFixed(2)} bps</div>
                    ${bidRows}
                </div>
            </section>`;
        }).join('');

        // 2. 3x3 Post-Fee Net Spread Matrix
        const feeMap = {
            binance: loadedConfig ? Number(loadedConfig.exchanges.binance.taker_fee_bps) : 7.5,
            okx: loadedConfig ? Number(loadedConfig.exchanges.okx.taker_fee_bps) : 10.0,
            bybit: loadedConfig ? Number(loadedConfig.exchanges.bybit.taker_fee_bps) : 10.0
        };
        const venues = ['binance', 'okx', 'bybit'];
        el('tbody-spread-matrix').innerHTML = venues.map((buyEx) => {
            const cells = venues.map((sellEx) => {
                if (buyEx === sellEx) return '<td class="num-right text-muted">—</td>';
                const bBook = spotMap[buyEx], sBook = spotMap[sellEx];
                if (!bBook || !sBook) return '<td class="num-right text-muted">—</td>';
                const quoteTest = sym.endsWith('USDT') ? testUsd : testUsd / 47500;
                const bFill = vwapBuyQuote(bBook.asks, quoteTest);
                if (!bFill) return '<td class="num-right text-muted">Thin</td>';
                const sFill = vwapSellBase(sBook.bids, bFill.base);
                if (!sFill) return '<td class="num-right text-muted">Thin</td>';
                const grossBps = ((sFill.avg - bFill.avg) / bFill.avg) * 10000;
                const netBps = grossBps - feeMap[buyEx] - feeMap[sellEx];
                const cls = netBps > 4 ? 'text-pos' : netBps > 0 ? 'text-warn' : 'text-neg';
                return `<td class="num-right ${cls}">${netBps >= 0 ? '+' : ''}${netBps.toFixed(2)} bps</td>`;
            }).join('');
            return `<tr><td><strong>Buy ${buyEx.toUpperCase()}</strong></td>${cells}</tr>`;
        }).join('');

        // 3. Funding Table
        el('tbody-funding').innerHTML = funding.map((f) => {
            const mark = Number(f.mark_price), idx = Number(f.index_price);
            const basis = idx > 0 ? ((mark - idx) / idx) * 10000 : 0;
            const rate = Number(f.funding_rate) * 10000;
            const apr = Number(f.funding_rate) * 3 * 365 * 100;
            return `<tr>
                <td><strong>${f.exchange.toUpperCase()}</strong></td>
                <td class="mono">${f.symbol}</td>
                <td class="num-right">${fmtPx(mark)} / ${fmtPx(idx)}</td>
                <td class="num-right ${basis >= 0 ? 'text-pos' : 'text-neg'}">${basis >= 0 ? '+' : ''}${basis.toFixed(2)} bps</td>
                <td class="num-right">${rate >= 0 ? '+' : ''}${rate.toFixed(2)} bps</td>
                <td class="num-right ${apr >= 25 ? 'text-pos' : ''}">${apr >= 0 ? '+' : ''}${apr.toFixed(1)}%</td>
            </tr>`;
        }).join('');
    }

    function renderPositionsAndSkew(positions, skewReport, wallets) {
        if (!positions.length) {
            el('tbody-positions').innerHTML = '<tr><td colspan="10" class="empty-row">No Spot-Perp hedged positions yet. Open Gateways &amp; Sandbox -> "Drill: Open Funding Hedge" or wait for live APR threshold trigger.</td></tr>';
        } else {
            el('tbody-positions').innerHTML = positions.map((p) => {
                const isOpen = p.status === 'open';
                const net = Number(p.net_pnl_usd || 0);
                const basisPnl = Number(p.unrealized_basis_pnl_usd || 0);
                const fundPnl = Number(p.accrued_funding_usd || 0);
                const actionHtml = isOpen
                    ? `<button type="button" class="btn btn-xs btn-warning" data-close-pos="${p.id}">平仓赎回 (Unwind)</button>`
                    : '<span class="text-muted mono">CLOSED</span>';
                return `<tr>
                    <td class="mono"><strong>${p.exchange.toUpperCase()} ${p.symbol}</strong></td>
                    <td><span class="tag ${isOpen ? 'tag-positive' : ''}">${p.status.toUpperCase()}</span></td>
                    <td class="num-right">${Number(p.base_qty).toFixed(4)}</td>
                    <td class="num-right">${fmtPx(p.entry_spot_price)} / ${fmtPx(p.entry_perp_price)}</td>
                    <td class="num-right">${fmtPx(p.current_spot_price)} / ${fmtPx(p.current_perp_price)}</td>
                    <td class="num-right text-pos">${Number(p.current_apr_pct).toFixed(1)}%</td>
                    <td class="num-right ${basisPnl >= 0 ? 'text-pos' : 'text-neg'}">${basisPnl >= 0 ? '+' : ''}$${basisPnl.toFixed(4)}</td>
                    <td class="num-right text-pos">+$${fundPnl.toFixed(4)} (${p.funding_settlements_count})</td>
                    <td class="num-right ${net >= 0 ? 'text-pos' : 'text-neg'}"><strong>${net >= 0 ? '+' : '-'}$${Math.abs(net).toFixed(4)}</strong></td>
                    <td class="num-right">${actionHtml}</td>
                </tr>`;
            }).join('');

            el('tbody-positions').querySelectorAll('[data-close-pos]').forEach((btn) => {
                btn.addEventListener('click', () => {
                    const id = btn.getAttribute('data-close-pos');
                    apiCall('POST', `/api/admin/positions/${id}/close`);
                });
            });
        }

        if (skewReport && skewReport.assets) {
            el('tbody-skew').innerHTML = skewReport.assets.map((row) => {
                const bn = Number((row.venue_shares_pct && row.venue_shares_pct.binance) || 0);
                const ok = Number((row.venue_shares_pct && row.venue_shares_pct.okx) || 0);
                const by = Number((row.venue_shares_pct && row.venue_shares_pct.bybit) || 0);
                const stTag = row.status === 'BALANCED'
                    ? '<span class="tag tag-positive">BALANCED</span>'
                    : row.status === 'ELEVATED_SKEW'
                        ? '<span class="tag tag-warning">ELEVATED</span>'
                        : '<span class="tag tag-negative">CRITICAL SKEW</span>';
                return `<tr>
                    <td class="mono"><strong>${row.asset}</strong></td>
                    <td class="num-right">${fmtNum(row.total_amount, 3)} ($${fmtNum(row.total_usd_value, 0)})</td>
                    <td>
                        <div class="skew-track">
                            <div class="skew-seg-bn" style="width:${bn}%"></div>
                            <div class="skew-seg-ok" style="width:${ok}%"></div>
                            <div class="skew-seg-by" style="width:${by}%"></div>
                        </div>
                    </td>
                    <td class="mono">${bn.toFixed(1)}% / ${ok.toFixed(1)}% / ${by.toFixed(1)}%</td>
                    <td>${stTag}</td>
                </tr>`;
            }).join('');

            const recs = skewReport.recommendations || [];
            el('rebalance-recs-box').innerHTML = recs.length
                ? recs.map((r, idx) => `<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;padding:7px 10px;margin-bottom:6px;background:var(--bg-elevated);border:1px solid var(--border-subtle);border-radius:4px;">
                    <span class="mono">Transfer <strong>${r.transfer_amount} ${r.asset}</strong> ($${r.estimated_usd_value}) from <strong>${r.from_exchange.toUpperCase()} → ${r.to_exchange.toUpperCase()}</strong></span>
                    <button type="button" class="btn btn-xs btn-primary" data-rebal-idx="${idx}">Execute Rebalance</button>
                </div>`).join('')
                : '<div class="mono text-pos" style="font-size:11.5px;">✓ Multi-exchange inventory evenly balanced across active venues (Dynamic Skew Bias active).</div>';

            el('rebalance-recs-box').querySelectorAll('[data-rebal-idx]').forEach((btn) => {
                btn.addEventListener('click', () => {
                    const r = recs[Number(btn.getAttribute('data-rebal-idx'))];
                    apiCall('POST', '/api/admin/portfolio/rebalance', {
                        from_exchange: r.from_exchange,
                        to_exchange: r.to_exchange,
                        asset: r.asset,
                        amount: r.transfer_amount
                    });
                });
            });
        }

        let totalEq = 0;
        el('tbody-wallets').innerHTML = wallets.map((w) => {
            const sb = w.spot_balances || {};
            const eq = Number(w.estimated_equity_usd || 0);
            totalEq += eq;
            return `<tr>
                <td><strong>${w.exchange.toUpperCase()}</strong></td>
                <td class="num-right">${fmtNum(sb.USDT || 0, 2)}</td>
                <td class="num-right">${fmtNum(sb.BTC || 0, 4)}</td>
                <td class="num-right">${fmtNum(sb.ETH || 0, 4)}</td>
                <td class="num-right">${fmtNum(sb.SOL || 0, 2)}</td>
                <td class="num-right">$${fmtNum(eq, 2)}</td>
            </tr>`;
        }).join('');
        el('total-equity-caption').textContent = `Total Equity: $${fmtNum(totalEq, 2)}`;
    }

    function renderAlertsTable(alerts) {
        if (!alerts.length) {
            el('tbody-alerts').innerHTML = '<tr><td colspan="4" class="empty-row">No risk alerts triggered.</td></tr>';
            return;
        }
        el('tbody-alerts').innerHTML = alerts.slice(0, 25).map((a) => {
            const cls = a.severity === 'critical' ? 'tag-negative' : a.severity === 'warning' ? 'tag-warning' : 'tag-cyan';
            return `<tr>
                <td class="mono text-muted">${fmtTime(a.timestamp_ms)}</td>
                <td><span class="tag ${cls}">${a.severity}</span></td>
                <td class="mono">${a.category}</td>
                <td style="white-space:normal;"><strong>${a.title}</strong> — ${a.message}</td>
            </tr>`;
        }).join('');
    }

    // --- Admin Hydration & Mutations ---
    async function loadAdminBackendData() {
        const authRes = await fetch('/api/auth/status', { headers: adminHeaders() }).then((r) => r.json()).catch(() => null);
        if (authRes) {
            el('auth-status-badge').textContent = !authRes.auth_required
                ? 'LOCAL OPERATOR (OPEN)'
                : authRes.authenticated ? 'TOKEN VERIFIED' : 'UNAUTHORIZED';
        }

        const cfgRes = await apiCall('GET', '/api/admin/config');
        if (cfgRes && cfgRes.config) {
            loadedConfig = cfgRes.config;
            if (cfgRes.sqlite_db) el('footer-db').textContent = `SQLite WAL: ${cfgRes.sqlite_db}`;
            hydrateForms(cfgRes.config, cfgRes.toml_raw);
        }

        const credRes = await fetch('/api/admin/credentials', { headers: adminHeaders() }).then((r) => r.ok ? r.json() : null).catch(() => null);
        if (credRes) {
            const setT = (id, ok, m) => { el(id).textContent = ok ? `READY (${m})` : 'UNSET'; el(id).className = ok ? 'tag tag-positive' : 'tag'; };
            setT('cred-tag-binance', credRes.binance_configured, credRes.binance_key_masked);
            setT('cred-tag-okx', credRes.okx_configured, credRes.okx_key_masked);
            setT('cred-tag-bybit', credRes.bybit_configured, credRes.bybit_key_masked);
        }

        const auditRes = await fetch('/api/admin/audit-logs', { headers: adminHeaders() }).then((r) => r.ok ? r.json() : null).catch(() => null);
        if (auditRes && auditRes.entries) {
            el('tbody-audit').innerHTML = auditRes.entries.map((e) => `<tr>
                <td class="mono text-muted">${fmtTime(e.timestamp_ms)}</td>
                <td class="mono">v${e.config_version}</td>
                <td><span class="tag tag-cyan">${e.category}</span></td>
                <td style="white-space:normal;"><strong>${e.action}</strong> — ${e.summary}</td>
            </tr>`).join('');
        }
    }

    function renderCycles() {
        el('tbody-tri-cycles').innerHTML = editingCycles.map((c, idx) => `<tr>
            <td class="mono"><strong>${c.name}</strong></td>
            <td class="mono text-muted">${c.leg1_symbol} → ${c.leg2_symbol} → ${c.leg3_symbol}</td>
            <td class="num-right"><button type="button" class="btn btn-xs btn-danger" data-del="${idx}">×</button></td>
        </tr>`).join('');
        el('tbody-tri-cycles').querySelectorAll('[data-del]').forEach((b) => {
            b.addEventListener('click', () => { editingCycles.splice(Number(b.getAttribute('data-del')), 1); renderCycles(); });
        });
    }

    function hydrateForms(cfg, tomlRaw) {
        el('cfg-spatial-enabled').checked = cfg.strategies.spatial.enabled;
        el('cfg-spatial-min-bps').value = cfg.strategies.spatial.min_net_spread_bps;
        el('cfg-spatial-notional').value = cfg.strategies.spatial.target_notional_usd;
        el('cfg-spatial-slip').value = cfg.strategies.spatial.slippage_buffer_bps;
        el('cfg-spatial-depth').value = cfg.strategies.spatial.min_depth_coverage_ratio;
        el('cfg-spatial-skew').value = cfg.strategies.spatial.inventory_skew_bias_bps;
        el('cfg-spatial-symbols').value = (cfg.strategies.spatial.symbols || []).join(', ');

        el('cfg-funding-enabled').checked = cfg.strategies.funding.enabled;
        el('cfg-funding-min-bps').value = cfg.strategies.funding.min_funding_rate_bps;
        el('cfg-funding-apr').value = cfg.strategies.funding.min_annualized_yield_pct;
        el('cfg-funding-exit-apr').value = cfg.strategies.funding.auto_exit_annualized_yield_pct;
        el('cfg-funding-basis').value = cfg.strategies.funding.max_adverse_basis_bps;
        el('cfg-funding-notional').value = cfg.strategies.funding.target_notional_usd;
        el('cfg-funding-max-pos').value = cfg.strategies.funding.max_open_positions;
        el('cfg-funding-symbols').value = (cfg.strategies.funding.symbols || []).join(', ');

        el('cfg-tri-enabled').checked = cfg.strategies.triangular.enabled;
        el('cfg-tri-min-bps').value = cfg.strategies.triangular.min_net_profit_bps;
        el('cfg-tri-notional').value = cfg.strategies.triangular.target_notional_usd;
        editingCycles = JSON.parse(JSON.stringify(cfg.strategies.triangular.cycles || []));
        renderCycles();

        el('risk-max-order').value = cfg.risk.max_order_notional_usd;
        el('risk-max-exp').value = cfg.risk.max_total_exposure_usd;
        el('risk-daily-dd').value = cfg.risk.max_daily_drawdown_usd;
        el('risk-max-skew').value = cfg.risk.max_inventory_skew_pct;
        el('risk-staleness').value = cfg.risk.max_book_staleness_ms;
        el('risk-max-fails').value = cfg.risk.max_consecutive_failures;
        el('risk-cooldown').value = cfg.risk.cooldown_ms_per_route;
        el('risk-sim-fail').value = cfg.risk.simulated_leg_failure_rate;

        if (cfg.alerts) {
            el('alert-enabled').checked = cfg.alerts.enabled;
            el('alert-feishu').value = cfg.alerts.feishu_webhook_url || '';
            el('alert-slack').value = cfg.alerts.slack_webhook_url || '';
            el('alert-tg-token').value = cfg.alerts.telegram_bot_token || '';
            el('alert-tg-chat').value = cfg.alerts.telegram_chat_id || '';
        }

        el('cfg-exec-mode').value = cfg.execution_mode;
        el('cfg-feed-mode').value = cfg.feed_mode;
        el('cfg-global-symbols').value = (cfg.symbols || []).join(', ');

        ['binance', 'okx', 'bybit'].forEach((ex) => {
            const e = cfg.exchanges[ex];
            el(`ex-${ex}-enabled`).checked = e.enabled;
            el(`ex-${ex}-maker`).value = e.maker_fee_bps;
            el(`ex-${ex}-taker`).value = e.taker_fee_bps;
            el(`ex-${ex}-perp`).value = e.perp_taker_fee_bps;
            el(`ex-${ex}-spot-ws`).value = e.spot_ws_url;
            el(`ex-${ex}-rest`).value = e.spot_rest_url;
        });

        el('toml-raw-editor').value = tomlRaw || '';
    }

    // Event bindings
    el('btn-pause-toggle').addEventListener('click', () => {
        apiCall('POST', '/api/control/pause', { paused: latestState ? !latestState.stats.engine_paused : true });
    });
    el('btn-kill-switch').addEventListener('click', () => {
        const active = latestState && latestState.risk.circuit_breaker_active;
        apiCall('POST', '/api/control/circuit-breaker', { action: active ? 'reset' : 'trip', reason: 'Operator manual kill-switch' });
    });
    el('btn-banner-reset').addEventListener('click', () => apiCall('POST', '/api/control/circuit-breaker', { action: 'reset' }));

    ['quick-spatial', 'quick-funding', 'quick-triangular'].forEach((id) => {
        const b = el(id);
        b.addEventListener('click', () => {
            const strat = b.getAttribute('data-strategy');
            const isOn = b.classList.contains('btn-success');
            apiCall('POST', '/api/control/strategy', { strategy: strat, enabled: !isOn });
        });
    });

    el('filter-strategy').addEventListener('change', () => latestState && renderBlotter(latestState.recent_executions || []));
    el('filter-status').addEventListener('change', () => latestState && renderBlotter(latestState.recent_executions || []));
    el('depth-symbol-select').addEventListener('change', () => latestState && renderDepthDesk(latestState.books || [], latestState.funding || []));
    el('depth-size-select').addEventListener('change', () => latestState && renderDepthDesk(latestState.books || [], latestState.funding || []));

    el('btn-settle-funding').addEventListener('click', () => apiCall('POST', '/api/admin/positions/settle-funding'));

    el('btn-add-cycle').addEventListener('click', () => {
        const a = el('new-cycle-a').value.trim().toUpperCase();
        const b = el('new-cycle-b').value.trim().toUpperCase();
        if (!a || !b || a === b) return showToast('Enter two distinct base assets', false);
        editingCycles.push({
            name: `USDT-${a}-${b}`, quote_asset: 'USDT', intermediate_a: a, intermediate_b: b,
            leg1_symbol: `${a}/USDT`, leg2_symbol: `${b}/${a}`, leg3_symbol: `${b}/USDT`
        });
        el('new-cycle-a').value = ''; el('new-cycle-b').value = '';
        renderCycles();
    });

    el('btn-save-strategies').addEventListener('click', async () => {
        const res = await apiCall('PUT', '/api/admin/config/strategies', {
            spatial: {
                enabled: el('cfg-spatial-enabled').checked,
                min_net_spread_bps: el('cfg-spatial-min-bps').value.trim(),
                target_notional_usd: el('cfg-spatial-notional').value.trim(),
                slippage_buffer_bps: el('cfg-spatial-slip').value.trim(),
                min_depth_coverage_ratio: el('cfg-spatial-depth').value.trim(),
                inventory_skew_bias_bps: el('cfg-spatial-skew').value.trim(),
                symbols: parseCsv(el('cfg-spatial-symbols').value)
            },
            funding: {
                enabled: el('cfg-funding-enabled').checked,
                min_funding_rate_bps: el('cfg-funding-min-bps').value.trim(),
                min_annualized_yield_pct: el('cfg-funding-apr').value.trim(),
                auto_exit_annualized_yield_pct: el('cfg-funding-exit-apr').value.trim(),
                max_adverse_basis_bps: el('cfg-funding-basis').value.trim(),
                target_notional_usd: el('cfg-funding-notional').value.trim(),
                max_open_positions: Number(el('cfg-funding-max-pos').value),
                symbols: parseCsv(el('cfg-funding-symbols').value)
            },
            triangular: {
                enabled: el('cfg-tri-enabled').checked,
                min_net_profit_bps: el('cfg-tri-min-bps').value.trim(),
                target_notional_usd: el('cfg-tri-notional').value.trim(),
                cycles: editingCycles
            }
        });
        if (res) loadAdminBackendData();
    });

    el('btn-save-risk').addEventListener('click', async () => {
        const res = await apiCall('PUT', '/api/admin/config/risk', {
            max_order_notional_usd: el('risk-max-order').value.trim(),
            max_total_exposure_usd: el('risk-max-exp').value.trim(),
            max_daily_drawdown_usd: el('risk-daily-dd').value.trim(),
            max_inventory_skew_pct: el('risk-max-skew').value.trim(),
            max_book_staleness_ms: Number(el('risk-staleness').value),
            max_consecutive_failures: Number(el('risk-max-fails').value),
            cooldown_ms_per_route: Number(el('risk-cooldown').value),
            simulated_leg_failure_rate: Number(el('risk-sim-fail').value)
        });
        if (res) loadAdminBackendData();
    });

    el('btn-save-alerts').addEventListener('click', () => {
        apiCall('PUT', '/api/admin/config/alerts', {
            enabled: el('alert-enabled').checked,
            feishu_webhook_url: el('alert-feishu').value.trim(),
            slack_webhook_url: el('alert-slack').value.trim(),
            telegram_bot_token: el('alert-tg-token').value.trim(),
            telegram_chat_id: el('alert-tg-chat').value.trim(),
            notify_on_rollback: true,
            notify_on_circuit_breaker: true,
            notify_on_skew: true
        });
    });

    el('btn-test-alert').addEventListener('click', () => apiCall('POST', '/api/admin/alerts/test'));
    el('btn-ack-alerts').addEventListener('click', () => apiCall('POST', '/api/admin/alerts/ack'));

    el('btn-save-exchanges').addEventListener('click', async () => {
        if (!loadedConfig) await loadAdminBackendData();
        const buildEx = (ex) => {
            const base = loadedConfig ? loadedConfig.exchanges[ex] : {};
            const sw = el(`ex-${ex}-spot-ws`).value.trim();
            const sr = el(`ex-${ex}-rest`).value.trim();
            return {
                enabled: el(`ex-${ex}-enabled`).checked,
                spot_ws_url: sw, perp_ws_url: base.perp_ws_url || sw,
                spot_rest_url: sr, perp_rest_url: base.perp_rest_url || sr,
                maker_fee_bps: el(`ex-${ex}-maker`).value.trim(),
                taker_fee_bps: el(`ex-${ex}-taker`).value.trim(),
                perp_taker_fee_bps: el(`ex-${ex}-perp`).value.trim()
            };
        };
        const res = await apiCall('PUT', '/api/admin/config/exchanges', {
            execution_mode: el('cfg-exec-mode').value,
            feed_mode: el('cfg-feed-mode').value,
            symbols: parseCsv(el('cfg-global-symbols').value),
            exchanges: { binance: buildEx('binance'), okx: buildEx('okx'), bybit: buildEx('bybit') }
        });
        if (res) loadAdminBackendData();
    });

    el('btn-save-creds').addEventListener('click', async () => {
        const res = await apiCall('PUT', '/api/admin/credentials', {
            binance_key: el('cred-binance-key').value,
            binance_secret: el('cred-binance-secret').value,
            okx_key: el('cred-okx-key').value,
            okx_secret: el('cred-okx-secret').value,
            okx_passphrase: el('cred-okx-pass').value,
            bybit_key: el('cred-bybit-key').value,
            bybit_secret: el('cred-bybit-secret').value
        });
        if (res) {
            ['cred-binance-key', 'cred-binance-secret', 'cred-okx-key', 'cred-okx-secret', 'cred-okx-pass', 'cred-bybit-key', 'cred-bybit-secret'].forEach((id) => { el(id).value = ''; });
            loadAdminBackendData();
        }
    });

    el('btn-set-balance').addEventListener('click', () => apiCall('POST', '/api/admin/portfolio/balance', {
        exchange: el('adj-exchange').value, asset: el('adj-asset').value, amount: el('adj-amount').value.trim()
    }));
    el('btn-reset-wallets').addEventListener('click', () => apiCall('POST', '/api/admin/portfolio/reset'));
    el('btn-clear-telemetry').addEventListener('click', () => apiCall('DELETE', '/api/admin/telemetry'));

    el('btn-sim-spatial').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'spatial' }));
    el('btn-sim-funding').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'funding' }));
    el('btn-sim-triangular').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'triangular' }));
    el('btn-sim-rollback').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'rollback' }));

    el('admin-token-input').value = adminToken;
    el('btn-save-token').addEventListener('click', () => {
        adminToken = el('admin-token-input').value.trim();
        sessionStorage.setItem('arb_admin_token', adminToken);
        showToast('Admin token saved', true);
        loadAdminBackendData();
    });
    el('btn-refresh-admin').addEventListener('click', loadAdminBackendData);
    el('btn-import-toml').addEventListener('click', async () => {
        const res = await apiCall('POST', '/api/admin/config/import-toml', { toml: el('toml-raw-editor').value });
        if (res) loadAdminBackendData();
    });
    el('btn-factory-reset').addEventListener('click', async () => {
        const res = await apiCall('POST', '/api/admin/config/reset');
        if (res) loadAdminBackendData();
    });

    applyI18n();
    loadAdminBackendData();
    fetch('/api/state').then((r) => r.json()).then(renderState).catch(() => {});
    connectWs();
})();
