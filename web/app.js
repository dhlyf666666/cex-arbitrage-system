(function () {
    'use strict';

    const I18N = {
        zh: {
            app_title: 'CEX 套利交易与配置管理平台',
            pause_engine: '暂停引擎',
            resume_engine: '恢复引擎',
            engage_kill: '触发紧急熔断',
            reset_cb: '重置熔断器',
            nav_dashboard: '1. 实时监控大盘',
            nav_strategies: '2. 策略参数配置后台',
            nav_exchanges: '3. 交易所、行情源与密钥',
            nav_risk: '4. 风控规则与账户资金',
            nav_system: '5. 配置持久化与审计日志',
            kpi_pnl: '累计已实现净收益',
            kpi_filled: '成功套利笔数',
            kpi_rollbacks: '单腿回滚平仓',
            kpi_latency: '微秒级派单耗时',
            kpi_ticks: '实时 L2 行情更新',
            kpi_risk: '风控引擎状态',
            quick_strats: '策略热开关',
            strat_spatial: '跨所现货套利',
            strat_funding: '期现资金费率',
            strat_tri: '单所三角套利',
            sim_lab: '仿真注入实验台',
            btn_sim_spatial: '注入跨所价差',
            btn_sim_funding: '注入高资金费率',
            btn_sim_tri: '注入三角套利',
            btn_sim_rb: '演练单腿失败回滚',
            panel_books: '跨交易所现货 L2 盘口矩阵',
            panel_funding: '期现资金费率与基差监控',
            panel_pnl: '累计已实现净收益曲线 (USD)',
            panel_wallets: '多交易所资金与永续对冲持仓',
            panel_execs: '多腿并发执行与单腿失败回滚审计日志',
            panel_signals: '实时套利信号与风控拦截流',
            export_csv: '导出 CSV',
            enabled: '启用',
            save_strategies: '保存并热更新策略配置',
            save_exchanges: '保存交易所与运行模式配置',
            save_creds: '更新实盘 API 密钥至内存保险箱',
            save_risk: '保存并热更新风控参数',
            btn_set_bal: '单独修改该交易所币种余额',
            btn_reset_wallets: '一键重置全部交易所初始资金与对冲仓位',
            btn_clear_pnl: '清空历史成交与收益曲线',
            btn_factory_reset: '恢复出厂默认配置 (default.toml)',
            btn_apply_toml: '校验并热导入整份 TOML 配置',
            audit_log_title: '后台配置变更与运维审计日志 (Audit Trail)',
            toml_editor_title: '运行时持久化 TOML 配置快照 (runtime_config.toml)'
        },
        en: {
            app_title: 'CEX Arbitrage Trading & Admin Platform',
            pause_engine: 'Pause Engine',
            resume_engine: 'Resume Engine',
            engage_kill: 'Engage Kill-Switch',
            reset_cb: 'Reset Circuit Breaker',
            nav_dashboard: '1. Live Trading Terminal',
            nav_strategies: '2. Strategy Config Admin',
            nav_exchanges: '3. Venues, Feeds & API Keys',
            nav_risk: '4. Risk Rules & Portfolio',
            nav_system: '5. Config Persistence & Audit',
            kpi_pnl: 'Net Realized PnL',
            kpi_filled: 'Filled Arbitrages',
            kpi_rollbacks: 'Single-Leg Rollbacks',
            kpi_latency: 'Dispatch Latency',
            kpi_ticks: 'Market L2 Updates',
            kpi_risk: 'Risk Guard State',
            quick_strats: 'Strategy Toggles',
            strat_spatial: 'Cross-CEX Spatial',
            strat_funding: 'Spot-Perp Funding',
            strat_tri: 'Triangular Cycle',
            sim_lab: 'Simulation Lab',
            btn_sim_spatial: 'Inject Spatial Spread',
            btn_sim_funding: 'Inject Funding Spike',
            btn_sim_tri: 'Inject Triangular Cycle',
            btn_sim_rb: 'Test Single-Leg Rollback',
            panel_books: 'Cross-Exchange Spot L2 Matrix',
            panel_funding: 'Spot-Perp Funding Rates & Basis',
            panel_pnl: 'Cumulative Realized PnL (USD)',
            panel_wallets: 'Multi-Exchange Wallets & Perp Hedges',
            panel_execs: 'Multi-Leg Execution & Rollback Audit Log',
            panel_signals: 'Detected Signals & Risk Guard Feed',
            export_csv: 'Export CSV',
            enabled: 'Enabled',
            save_strategies: 'Save & Hot-Apply Strategy Config',
            save_exchanges: 'Save Venues & Runtime Modes',
            save_creds: 'Update API Keys in Memory Vault',
            save_risk: 'Save & Hot-Apply Risk Thresholds',
            btn_set_bal: 'Update Venue Asset Balance',
            btn_reset_wallets: 'Reset All Paper Wallets & Hedges',
            btn_clear_pnl: 'Clear Execution & PnL History',
            btn_factory_reset: 'Restore Factory Defaults (default.toml)',
            btn_apply_toml: 'Validate & Hot-Import TOML Config',
            audit_log_title: 'Admin Configuration & Operations Audit Trail',
            toml_editor_title: 'Persisted Runtime TOML Snapshot (runtime_config.toml)'
        }
    };

    let lang = localStorage.getItem('arb_lang') || 'zh';
    let adminToken = sessionStorage.getItem('arb_admin_token') || '';
    let latestState = null;
    let loadedConfig = null;
    let editingCycles = [];
    let ws = null;
    let toastTimer = null;

    const el = (id) => document.getElementById(id);

    function t(key) {
        return (I18N[lang] && I18N[lang][key]) || key;
    }

    function applyI18n() {
        document.querySelectorAll('[data-i18n]').forEach((node) => {
            const key = node.getAttribute('data-i18n');
            if (I18N[lang][key]) {
                node.textContent = I18N[lang][key];
            }
        });
        if (latestState) {
            el('btn-pause-toggle').textContent = latestState.stats.engine_paused
                ? t('resume_engine')
                : t('pause_engine');
        }
    }

    function showToast(msg, ok = true) {
        const box = el('toast-box');
        box.textContent = msg;
        box.className = `toast visible ${ok ? 'ok' : 'err'}`;
        if (toastTimer) clearTimeout(toastTimer);
        toastTimer = setTimeout(() => box.classList.remove('visible'), 3600);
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

    function fmtNum(val, decimals = 2) {
        const n = Number(val || 0);
        return n.toLocaleString('en-US', {
            minimumFractionDigits: decimals,
            maximumFractionDigits: decimals
        });
    }

    function fmtPrice(val) {
        const n = Number(val || 0);
        if (n >= 1000) return fmtNum(n, 2);
        if (n >= 1) return fmtNum(n, 4);
        return fmtNum(n, 6);
    }

    function fmtTime(ms) {
        return new Date(ms).toTimeString().split(' ')[0];
    }

    function parseCsvList(raw) {
        return String(raw || '')
            .split(',')
            .map((s) => s.trim().toUpperCase())
            .filter(Boolean);
    }

    // Tab navigation
    document.querySelectorAll('.nav-tab').forEach((tab) => {
        tab.addEventListener('click', () => {
            document.querySelectorAll('.nav-tab').forEach((b) => b.classList.remove('active'));
            document.querySelectorAll('.view-pane').forEach((v) => v.classList.remove('active'));
            tab.classList.add('active');
            const viewId = tab.getAttribute('data-view');
            el(viewId).classList.add('active');
            if (viewId !== 'view-dashboard') {
                loadAdminBackendData();
            }
        });
    });

    el('btn-lang-switch').addEventListener('click', () => {
        lang = lang === 'zh' ? 'en' : 'zh';
        localStorage.setItem('arb_lang', lang);
        applyI18n();
    });

    function connectWebSocket() {
        const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
        ws = new WebSocket(`${proto}//${window.location.host}/ws`);

        ws.onopen = () => {
            el('ws-status-dot').classList.remove('offline');
            el('ws-status-text').textContent = 'LIVE WS';
        };

        ws.onmessage = (ev) => {
            try {
                renderDashboardState(JSON.parse(ev.data));
            } catch (e) {
                console.error(e);
            }
        };

        ws.onclose = () => {
            el('ws-status-dot').classList.add('offline');
            el('ws-status-text').textContent = 'RECONNECTING';
            setTimeout(connectWebSocket, 1500);
        };
    }

    function renderDashboardState(state) {
        latestState = state;
        const { stats, risk, books, funding, wallets, recent_opportunities, recent_executions, pnl_curve } = state;

        el('exec-mode-tag').textContent = stats.execution_mode === 'live' ? 'LIVE EXEC' : 'PAPER';
        el('exec-mode-tag').className = stats.execution_mode === 'live' ? 'tag tag-warning' : 'tag tag-cyan';
        el('feed-mode-tag').textContent = String(stats.feed_mode).replace('_', ' ').toUpperCase();
        el('cfg-ver-tag').textContent = `CFG v${stats.config_version || 1}`;
        el('uptime-tag').textContent = `UP ${stats.uptime_secs}s`;

        el('btn-pause-toggle').textContent = stats.engine_paused ? t('resume_engine') : t('pause_engine');

        const killBtn = el('btn-kill-switch');
        const banner = el('risk-alert-banner');
        if (risk.circuit_breaker_active) {
            banner.classList.add('visible');
            el('risk-alert-message').textContent = `Circuit Breaker Tripped: ${risk.circuit_breaker_reason || 'Manual halt'}`;
            killBtn.textContent = t('reset_cb');
            killBtn.className = 'btn btn-warning';
            el('kpi-risk-state').textContent = 'HALTED';
            el('kpi-risk-state').className = 'kpi-value text-neg';
        } else {
            banner.classList.remove('visible');
            killBtn.textContent = t('engage_kill');
            killBtn.className = 'btn btn-danger';
            el('kpi-risk-state').textContent = stats.engine_paused ? 'PAUSED' : 'ARMED';
            el('kpi-risk-state').className = stats.engine_paused ? 'kpi-value text-warn' : 'kpi-value text-pos';
        }

        const pnl = Number(stats.cumulative_pnl_usd || 0);
        const pnlEl = el('kpi-pnl');
        pnlEl.textContent = `${pnl >= 0 ? '+' : '-'}$${fmtNum(Math.abs(pnl), 4)}`;
        pnlEl.className = `kpi-value ${pnl > 0 ? 'text-pos' : pnl < 0 ? 'text-neg' : ''}`;

        el('kpi-fees').textContent = `Fees: $${fmtNum(stats.cumulative_fees_usd, 4)}`;
        el('kpi-filled').textContent = stats.trades_filled;
        el('kpi-detected').textContent = `${stats.opportunities_detected} signals`;
        el('kpi-rollbacks').textContent = stats.trades_rolled_back;
        el('kpi-rejections').textContent = `${risk.total_rejected_count} risk blocks`;
        el('kpi-latency').textContent = `${stats.last_latency_us} us`;
        el('kpi-avg-latency').textContent = `Avg: ${stats.avg_latency_us} us`;
        el('kpi-ticks').textContent = Number(stats.market_updates_total).toLocaleString();
        el('kpi-fail-counter').textContent = `Fails: ${risk.consecutive_failures} / ${risk.max_consecutive_failures}`;

        const enabledSet = new Set(stats.enabled_strategies || []);
        ['spatial', 'funding_rate', 'triangular'].forEach((key) => {
            const btnId = key === 'funding_rate' ? 'toggle-funding' : `toggle-${key}`;
            const btn = el(btnId);
            if (btn) btn.classList.toggle('active', enabledSet.has(key));
        });

        renderOrderbooks(books || []);
        renderFunding(funding || []);
        renderWallets(wallets || []);
        renderPnlChart(pnl_curve || []);
        renderExecutions(recent_executions || []);
        renderSignalsAndRisk(recent_opportunities || [], risk.recent_rejections || []);
    }

    function renderOrderbooks(books) {
        const spotBooks = books.filter((b) => b.instrument === 'spot');
        const bySymbol = new Map();
        spotBooks.forEach((b) => {
            if (!bySymbol.has(b.symbol)) bySymbol.set(b.symbol, {});
            bySymbol.get(b.symbol)[b.exchange] = b;
        });
        const symbols = Array.from(bySymbol.keys());
        if (!symbols.length) return;

        let globalMax = -Infinity;
        let globalLabel = '';

        el('tbody-orderbooks').innerHTML = symbols.map((sym) => {
            const row = bySymbol.get(sym);
            let minAsk = Infinity, maxBid = -Infinity, minEx = '', maxEx = '';
            const fmtCell = (ex) => {
                const b = row[ex];
                if (!b || !b.bids.length || !b.asks.length) return '<span class="text-muted">—</span>';
                const bid = Number(b.bids[0].price);
                const ask = Number(b.asks[0].price);
                if (ask < minAsk) { minAsk = ask; minEx = ex; }
                if (bid > maxBid) { maxBid = bid; maxEx = ex; }
                const isLive = b.source === 'live_ws';
                return `<span class="mono">${fmtPrice(bid)} / ${fmtPrice(ask)}</span> <span class="feed-badge ${isLive ? 'live' : ''}">${isLive ? 'LIVE' : 'SIM'}</span>`;
            };
            const cB = fmtCell('binance'), cO = fmtCell('okx'), cY = fmtCell('bybit');
            let sp = 0;
            if (minAsk < Infinity && maxBid > -Infinity && minAsk > 0) {
                sp = ((maxBid - minAsk) / minAsk) * 10000;
                if (sp > globalMax && minEx !== maxEx) {
                    globalMax = sp;
                    globalLabel = `${sym}: Buy ${minEx.toUpperCase()} / Sell ${maxEx.toUpperCase()} (${sp >= 0 ? '+' : ''}${sp.toFixed(2)} bps gross)`;
                }
            }
            const cls = sp > 15 ? 'text-pos' : sp > 0 ? 'text-warn' : 'text-muted';
            return `<tr>
                <td class="mono"><strong>${sym}</strong></td>
                <td>${cB}</td><td>${cO}</td><td>${cY}</td>
                <td class="num-right ${cls}">${sp >= 0 ? '+' : ''}${sp.toFixed(2)} bps</td>
            </tr>`;
        }).join('');
        if (globalLabel) el('best-spread-caption').textContent = globalLabel;
    }

    function renderFunding(funding) {
        if (!funding.length) return;
        el('tbody-funding').innerHTML = funding.map((f) => {
            const mark = Number(f.mark_price), idx = Number(f.index_price);
            const basis = idx > 0 ? ((mark - idx) / idx) * 10000 : 0;
            const rateBps = Number(f.funding_rate) * 10000;
            const apr = Number(f.funding_rate) * 3 * 365 * 100;
            return `<tr>
                <td><strong>${f.exchange.toUpperCase()}</strong></td>
                <td class="mono">${f.symbol}</td>
                <td class="num-right">${fmtPrice(mark)}</td>
                <td class="num-right">${fmtPrice(idx)}</td>
                <td class="num-right ${basis >= 0 ? 'text-pos' : 'text-neg'}">${basis >= 0 ? '+' : ''}${basis.toFixed(2)}</td>
                <td class="num-right">${rateBps >= 0 ? '+' : ''}${rateBps.toFixed(2)} bps</td>
                <td class="num-right ${apr >= 25 ? 'text-pos' : ''}">${apr >= 0 ? '+' : ''}${apr.toFixed(2)}%</td>
            </tr>`;
        }).join('');
    }

    function renderWallets(wallets) {
        if (!wallets.length) return;
        let totalEq = 0;
        el('tbody-wallets').innerHTML = wallets.map((w) => {
            const sb = w.spot_balances || {};
            const perps = Object.entries(w.perp_positions || {});
            const perpHtml = perps.length
                ? perps.map(([s, q]) => `<span class="tag tag-warning">${s}: ${Number(q).toFixed(4)}</span>`).join(' ')
                : '<span class="text-muted">Flat</span>';
            const eq = Number(w.estimated_equity_usd || 0);
            totalEq += eq;
            return `<tr>
                <td><strong>${w.exchange.toUpperCase()}</strong></td>
                <td class="num-right">${fmtNum(sb.USDT || 0, 2)}</td>
                <td class="num-right">${fmtNum(sb.BTC || 0, 4)}</td>
                <td class="num-right">${fmtNum(sb.ETH || 0, 4)}</td>
                <td class="num-right">${fmtNum(sb.SOL || 0, 2)}</td>
                <td>${perpHtml}</td>
                <td class="num-right">$${fmtNum(eq, 2)}</td>
            </tr>`;
        }).join('');
        el('total-equity-caption').textContent = `Total Equity: $${fmtNum(totalEq, 2)}`;
    }

    function renderPnlChart(points) {
        const svg = el('pnl-svg');
        const w = 600, h = 170, padX = 12, padY = 18;
        el('pnl-points-caption').textContent = `${Math.max(0, points.length - 1)} trades`;
        if (!points || points.length < 2) {
            svg.innerHTML = `<line x1="${padX}" y1="${h / 2}" x2="${w - padX}" y2="${h / 2}" stroke="hsl(216,15%,20%)" stroke-dasharray="4 4" />
                <text x="${w / 2}" y="${h / 2 - 8}" fill="hsl(215,12%,48%)" font-size="11" font-family="JetBrains Mono" text-anchor="middle">Awaiting realized trades for equity curve</text>`;
            return;
        }
        const vals = points.map((p) => Number(p.cumulative_pnl_usd || 0));
        let minV = Math.min(0, ...vals), maxV = Math.max(0, ...vals);
        if (Math.abs(maxV - minV) < 0.01) { maxV += 1; minV -= 1; }
        const mapX = (i) => padX + (i / (vals.length - 1)) * (w - padX * 2);
        const mapY = (v) => padY + (1 - (v - minV) / (maxV - minV)) * (h - padY * 2);
        const zeroY = mapY(0);
        const coords = vals.map((v, i) => `${mapX(i).toFixed(1)},${mapY(v).toFixed(1)}`);
        const lastVal = vals[vals.length - 1];
        const stroke = lastVal >= 0 ? 'hsl(154, 66%, 46%)' : 'hsl(4, 76%, 58%)';
        const fill = lastVal >= 0 ? 'hsla(154, 66%, 46%, 0.14)' : 'hsla(4, 76%, 58%, 0.14)';
        const area = `${mapX(0).toFixed(1)},${zeroY.toFixed(1)} ${coords.join(' ')} ${mapX(vals.length - 1).toFixed(1)},${zeroY.toFixed(1)}`;
        svg.innerHTML = `
            <line x1="${padX}" y1="${zeroY.toFixed(1)}" x2="${w - padX}" y2="${zeroY.toFixed(1)}" stroke="hsl(216,15%,23%)" stroke-dasharray="3 3" />
            <polygon points="${area}" fill="${fill}" />
            <polyline points="${coords.join(' ')}" fill="none" stroke="${stroke}" stroke-width="2" stroke-linejoin="round" />
            <text x="${padX}" y="12" fill="hsl(214,14%,68%)" font-size="10" font-family="JetBrains Mono">Max: $${maxV.toFixed(3)}</text>
            <text x="${padX}" y="${h - 4}" fill="hsl(215,12%,48%)" font-size="10" font-family="JetBrains Mono">Min: $${minV.toFixed(3)}</text>`;
    }

    function renderExecutions(execs) {
        if (!execs.length) {
            el('tbody-executions').innerHTML = '<tr><td colspan="6" class="empty-row">No trades executed yet.</td></tr>';
            return;
        }
        el('tbody-executions').innerHTML = execs.slice(0, 25).map((ex) => {
            const isFilled = ex.status === 'filled';
            const tag = isFilled ? '<span class="tag tag-positive">FILLED</span>' : '<span class="tag tag-warning">ROLLED BACK</span>';
            const legs = (ex.leg_results || []).map((l) => l.success
                ? `<span>✓ ${l.side.toUpperCase()} ${l.exchange.toUpperCase()} ${Number(l.filled_qty).toFixed(5)} ${l.symbol} (${l.instrument.toUpperCase()}) @ ${fmtPrice(l.avg_fill_price)}</span>`
                : `<span class="text-neg">✗ ${l.side.toUpperCase()} ${l.exchange.toUpperCase()} ${l.symbol} FAILED (${l.error || 'rejected'})</span>`
            );
            (ex.rollback_results || []).forEach((rb) => {
                legs.push(`<span class="text-warn">↺ UNWIND ${rb.side.toUpperCase()} ${rb.exchange.toUpperCase()} ${Number(rb.filled_qty).toFixed(5)} ${rb.symbol} @ ${fmtPrice(rb.avg_fill_price)}</span>`);
            });
            const pnl = Number(ex.realized_pnl_usd || 0);
            return `<tr>
                <td class="mono text-muted">${fmtTime(ex.timestamp_ms)}</td>
                <td><span class="tag">${ex.strategy.toUpperCase()}</span></td>
                <td>${tag}</td>
                <td><div class="legs-inline">${legs.join('')}</div></td>
                <td class="num-right">${ex.total_latency_us} us</td>
                <td class="num-right ${pnl >= 0 ? 'text-pos' : 'text-neg'}">${pnl >= 0 ? '+' : '-'}$${fmtNum(Math.abs(pnl), 4)}</td>
            </tr>`;
        }).join('');
    }

    function renderSignalsAndRisk(opps, rejections) {
        const combined = [];
        opps.slice(0, 15).forEach((o) => combined.push({
            ts: o.detected_at_ms,
            badge: `<span class="tag tag-cyan">${o.strategy.toUpperCase()}</span>`,
            text: o.summary,
            edge: `+${Number(o.net_edge_bps).toFixed(2)} bps`,
            cls: 'text-pos'
        }));
        rejections.slice(0, 10).forEach((r) => combined.push({
            ts: r.timestamp_ms,
            badge: '<span class="tag tag-negative">RISK BLOCK</span>',
            text: r.reason,
            edge: 'BLOCKED',
            cls: 'text-neg'
        }));
        combined.sort((a, b) => b.ts - a.ts);
        if (!combined.length) return;
        el('tbody-signals').innerHTML = combined.slice(0, 22).map((i) => `<tr>
            <td class="mono text-muted">${fmtTime(i.ts)}</td>
            <td>${i.badge}</td>
            <td style="white-space: normal; max-width: 360px;">${i.text}</td>
            <td class="num-right ${i.cls}">${i.edge}</td>
        </tr>`).join('');
    }

    // --- Admin Backend Hydration & Form Submission ---
    async function loadAdminBackendData() {
        const authRes = await fetch('/api/auth/status', { headers: adminHeaders() }).then((r) => r.json()).catch(() => null);
        if (authRes) {
            const b = el('auth-status-badge');
            if (!authRes.auth_required) {
                b.textContent = 'LOCAL OPERATOR MODE (NO TOKEN REQUIRED)';
                b.className = 'tag tag-positive';
            } else if (authRes.authenticated) {
                b.textContent = 'TOKEN AUTHENTICATED';
                b.className = 'tag tag-positive';
            } else {
                b.textContent = 'TOKEN REQUIRED (UNAUTHORIZED)';
                b.className = 'tag tag-negative';
            }
        }

        const cfgRes = await apiCall('GET', '/api/admin/config');
        if (cfgRes && cfgRes.config) {
            loadedConfig = cfgRes.config;
            populateConfigForms(cfgRes.config, cfgRes.toml_raw, cfgRes.runtime_file);
        }

        const credRes = await fetch('/api/admin/credentials', { headers: adminHeaders() }).then((r) => r.ok ? r.json() : null).catch(() => null);
        if (credRes) {
            renderCredentialsStatus(credRes);
        }

        const auditRes = await fetch('/api/admin/audit-logs', { headers: adminHeaders() }).then((r) => r.ok ? r.json() : null).catch(() => null);
        if (auditRes && auditRes.entries) {
            renderAuditLogs(auditRes.entries);
        }
    }

    function renderTriCyclesTable() {
        el('tbody-tri-cycles').innerHTML = editingCycles.map((c, idx) => `<tr>
            <td class="mono"><strong>${c.name}</strong></td>
            <td class="mono text-muted">${c.leg1_symbol} → ${c.leg2_symbol} → ${c.leg3_symbol}</td>
            <td class="num-right"><button type="button" class="btn btn-danger" data-del-cycle="${idx}" style="height:22px;padding:0 7px;">×</button></td>
        </tr>`).join('');

        el('tbody-tri-cycles').querySelectorAll('[data-del-cycle]').forEach((btn) => {
            btn.addEventListener('click', () => {
                const i = Number(btn.getAttribute('data-del-cycle'));
                editingCycles.splice(i, 1);
                renderTriCyclesTable();
            });
        });
    }

    function populateConfigForms(cfg, tomlRaw, runtimeFile) {
        // View 2: Strategies
        el('cfg-spatial-enabled').checked = cfg.strategies.spatial.enabled;
        el('cfg-spatial-min-bps').value = cfg.strategies.spatial.min_net_spread_bps;
        el('cfg-spatial-notional').value = cfg.strategies.spatial.target_notional_usd;
        el('cfg-spatial-slip').value = cfg.strategies.spatial.slippage_buffer_bps;
        el('cfg-spatial-symbols').value = (cfg.strategies.spatial.symbols || []).join(', ');

        el('cfg-funding-enabled').checked = cfg.strategies.funding.enabled;
        el('cfg-funding-min-bps').value = cfg.strategies.funding.min_funding_rate_bps;
        el('cfg-funding-apr').value = cfg.strategies.funding.min_annualized_yield_pct;
        el('cfg-funding-basis').value = cfg.strategies.funding.max_adverse_basis_bps;
        el('cfg-funding-notional').value = cfg.strategies.funding.target_notional_usd;
        el('cfg-funding-symbols').value = (cfg.strategies.funding.symbols || []).join(', ');

        el('cfg-tri-enabled').checked = cfg.strategies.triangular.enabled;
        el('cfg-tri-min-bps').value = cfg.strategies.triangular.min_net_profit_bps;
        el('cfg-tri-notional').value = cfg.strategies.triangular.target_notional_usd;
        editingCycles = JSON.parse(JSON.stringify(cfg.strategies.triangular.cycles || []));
        renderTriCyclesTable();

        // View 3: Exchanges & Modes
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

        // View 4: Risk & Paper
        el('risk-max-order').value = cfg.risk.max_order_notional_usd;
        el('risk-max-exp').value = cfg.risk.max_total_exposure_usd;
        el('risk-staleness').value = cfg.risk.max_book_staleness_ms;
        el('risk-max-fails').value = cfg.risk.max_consecutive_failures;
        el('risk-cooldown').value = cfg.risk.cooldown_ms_per_route;
        el('risk-sim-fail').value = cfg.risk.simulated_leg_failure_rate;
        el('paper-init-usdt').value = cfg.paper.initial_usdt;
        el('paper-init-btc').value = cfg.paper.initial_btc;

        // View 5: Raw TOML
        el('toml-raw-editor').value = tomlRaw || '';
        if (runtimeFile) el('runtime-file-label').textContent = runtimeFile;
    }

    function renderCredentialsStatus(st) {
        const setTag = (id, ok, masked) => {
            const node = el(id);
            node.textContent = ok ? `READY (${masked})` : 'NOT SET';
            node.className = ok ? 'tag tag-positive' : 'tag';
        };
        setTag('cred-tag-binance', st.binance_configured, st.binance_key_masked);
        setTag('cred-tag-okx', st.okx_configured, st.okx_key_masked);
        setTag('cred-tag-bybit', st.bybit_configured, st.bybit_key_masked);
        el('creds-summary-badge').textContent = st.any_live_ready
            ? 'Live Execution Credentials Ready'
            : 'No Live API Keys Configured (Paper Mode Safe)';
    }

    function renderAuditLogs(entries) {
        if (!entries.length) {
            el('tbody-audit').innerHTML = '<tr><td colspan="4" class="empty-row">No configuration mutations logged yet.</td></tr>';
            return;
        }
        el('tbody-audit').innerHTML = entries.map((e) => `<tr>
            <td class="mono text-muted">${fmtTime(e.timestamp_ms)}</td>
            <td class="mono">v${e.config_version}</td>
            <td><span class="tag tag-cyan">${e.category}</span></td>
            <td style="white-space: normal;"><strong>${e.action}</strong> — ${e.summary}</td>
        </tr>`).join('');
    }

    // Dashboard controls
    el('btn-pause-toggle').addEventListener('click', () => {
        const nextPaused = latestState ? !latestState.stats.engine_paused : true;
        apiCall('POST', '/api/control/pause', { paused: nextPaused });
    });

    el('btn-kill-switch').addEventListener('click', () => {
        const active = latestState && latestState.risk.circuit_breaker_active;
        apiCall('POST', '/api/control/circuit-breaker', {
            action: active ? 'reset' : 'trip',
            reason: 'Operator manual kill-switch engaged via Web Platform'
        });
    });

    el('btn-banner-reset').addEventListener('click', () => {
        apiCall('POST', '/api/control/circuit-breaker', { action: 'reset' });
    });

    ['toggle-spatial', 'toggle-funding', 'toggle-triangular'].forEach((id) => {
        const btn = el(id);
        btn.addEventListener('click', () => {
            apiCall('POST', '/api/control/strategy', {
                strategy: btn.getAttribute('data-strategy'),
                enabled: !btn.classList.contains('active')
            });
        });
    });

    el('btn-sim-spatial').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'spatial' }));
    el('btn-sim-funding').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'funding' }));
    el('btn-sim-triangular').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'triangular' }));
    el('btn-sim-rollback').addEventListener('click', () => apiCall('POST', '/api/sim/inject', { scenario: 'rollback' }));

    // Admin View 2: Add Cycle & Save Strategies
    el('btn-add-cycle').addEventListener('click', () => {
        const a = el('new-cycle-a').value.trim().toUpperCase();
        const b = el('new-cycle-b').value.trim().toUpperCase();
        if (!a || !b || a === b) {
            showToast('Please enter two distinct intermediate assets (e.g. BTC and SOL)', false);
            return;
        }
        editingCycles.push({
            name: `USDT-${a}-${b}`,
            quote_asset: 'USDT',
            intermediate_a: a,
            intermediate_b: b,
            leg1_symbol: `${a}/USDT`,
            leg2_symbol: `${b}/${a}`,
            leg3_symbol: `${b}/USDT`
        });
        el('new-cycle-a').value = '';
        el('new-cycle-b').value = '';
        renderTriCyclesTable();
    });

    el('btn-save-strategies').addEventListener('click', async () => {
        const payload = {
            spatial: {
                enabled: el('cfg-spatial-enabled').checked,
                min_net_spread_bps: el('cfg-spatial-min-bps').value.trim(),
                target_notional_usd: el('cfg-spatial-notional').value.trim(),
                slippage_buffer_bps: el('cfg-spatial-slip').value.trim(),
                symbols: parseCsvList(el('cfg-spatial-symbols').value)
            },
            funding: {
                enabled: el('cfg-funding-enabled').checked,
                min_funding_rate_bps: el('cfg-funding-min-bps').value.trim(),
                min_annualized_yield_pct: el('cfg-funding-apr').value.trim(),
                max_adverse_basis_bps: el('cfg-funding-basis').value.trim(),
                target_notional_usd: el('cfg-funding-notional').value.trim(),
                symbols: parseCsvList(el('cfg-funding-symbols').value)
            },
            triangular: {
                enabled: el('cfg-tri-enabled').checked,
                min_net_profit_bps: el('cfg-tri-min-bps').value.trim(),
                target_notional_usd: el('cfg-tri-notional').value.trim(),
                cycles: editingCycles
            }
        };
        const res = await apiCall('PUT', '/api/admin/config/strategies', payload);
        if (res) loadAdminBackendData();
    });

    // Admin View 3: Save Exchanges & Credentials
    el('btn-save-exchanges').addEventListener('click', async () => {
        if (!loadedConfig) await loadAdminBackendData();
        const buildEx = (ex) => {
            const base = loadedConfig ? loadedConfig.exchanges[ex] : {};
            const spotWs = el(`ex-${ex}-spot-ws`).value.trim();
            const rest = el(`ex-${ex}-rest`).value.trim();
            return {
                enabled: el(`ex-${ex}-enabled`).checked,
                spot_ws_url: spotWs,
                perp_ws_url: base.perp_ws_url || spotWs,
                spot_rest_url: rest,
                perp_rest_url: base.perp_rest_url || rest,
                maker_fee_bps: el(`ex-${ex}-maker`).value.trim(),
                taker_fee_bps: el(`ex-${ex}-taker`).value.trim(),
                perp_taker_fee_bps: el(`ex-${ex}-perp`).value.trim()
            };
        };
        const payload = {
            execution_mode: el('cfg-exec-mode').value,
            feed_mode: el('cfg-feed-mode').value,
            symbols: parseCsvList(el('cfg-global-symbols').value),
            exchanges: {
                binance: buildEx('binance'),
                okx: buildEx('okx'),
                bybit: buildEx('bybit')
            }
        };
        const res = await apiCall('PUT', '/api/admin/config/exchanges', payload);
        if (res) loadAdminBackendData();
    });

    el('btn-save-creds').addEventListener('click', async () => {
        const payload = {
            binance_key: el('cred-binance-key').value,
            binance_secret: el('cred-binance-secret').value,
            okx_key: el('cred-okx-key').value,
            okx_secret: el('cred-okx-secret').value,
            okx_passphrase: el('cred-okx-pass').value,
            bybit_key: el('cred-bybit-key').value,
            bybit_secret: el('cred-bybit-secret').value
        };
        const res = await apiCall('PUT', '/api/admin/credentials', payload);
        if (res) {
            ['cred-binance-key', 'cred-binance-secret', 'cred-okx-key', 'cred-okx-secret', 'cred-okx-pass', 'cred-bybit-key', 'cred-bybit-secret']
                .forEach((id) => { el(id).value = ''; });
            loadAdminBackendData();
        }
    });

    // Admin View 4: Risk & Portfolio
    el('btn-save-risk').addEventListener('click', async () => {
        const payload = {
            max_order_notional_usd: el('risk-max-order').value.trim(),
            max_total_exposure_usd: el('risk-max-exp').value.trim(),
            max_book_staleness_ms: Number(el('risk-staleness').value),
            max_consecutive_failures: Number(el('risk-max-fails').value),
            cooldown_ms_per_route: Number(el('risk-cooldown').value),
            simulated_leg_failure_rate: Number(el('risk-sim-fail').value)
        };
        const res = await apiCall('PUT', '/api/admin/config/risk', payload);
        if (res) loadAdminBackendData();
    });

    el('btn-set-balance').addEventListener('click', () => {
        apiCall('POST', '/api/admin/portfolio/balance', {
            exchange: el('adj-exchange').value,
            asset: el('adj-asset').value,
            amount: el('adj-amount').value.trim()
        });
    });

    el('btn-reset-wallets').addEventListener('click', () => {
        const basePaper = loadedConfig ? loadedConfig.paper : { initial_eth: '8.0', initial_sol: '120.0' };
        apiCall('POST', '/api/admin/portfolio/reset', {
            initial_usdt: el('paper-init-usdt').value.trim(),
            initial_btc: el('paper-init-btc').value.trim(),
            initial_eth: String(basePaper.initial_eth || '8.0'),
            initial_sol: String(basePaper.initial_sol || '120.0')
        });
    });

    el('btn-clear-telemetry').addEventListener('click', () => {
        apiCall('DELETE', '/api/admin/telemetry');
    });

    // Admin View 5: System Auth, TOML Import, Factory Reset
    el('admin-token-input').value = adminToken;
    el('btn-save-token').addEventListener('click', () => {
        adminToken = el('admin-token-input').value.trim();
        sessionStorage.setItem('arb_admin_token', adminToken);
        showToast('Admin authentication token saved to session', true);
        loadAdminBackendData();
    });

    el('btn-refresh-admin').addEventListener('click', loadAdminBackendData);

    el('btn-import-toml').addEventListener('click', async () => {
        const res = await apiCall('POST', '/api/admin/config/import-toml', {
            toml: el('toml-raw-editor').value
        });
        if (res) loadAdminBackendData();
    });

    el('btn-factory-reset').addEventListener('click', async () => {
        const res = await apiCall('POST', '/api/admin/config/reset');
        if (res) loadAdminBackendData();
    });

    // Boot
    applyI18n();
    fetch('/api/state').then((r) => r.json()).then(renderDashboardState).catch(() => {});
    connectWebSocket();
})();
