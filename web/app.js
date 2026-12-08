(function () {
    'use strict';

    let latestState = null;
    let ws = null;

    const el = (id) => document.getElementById(id);

    function fmtNum(val, decimals = 2) {
        const n = Number(val || 0);
        return n.toLocaleString('en-US', {
            minimumFractionDigits: decimals,
            maximumFractionDigits: decimals,
        });
    }

    function fmtPrice(val) {
        const n = Number(val || 0);
        if (n >= 1000) return fmtNum(n, 2);
        if (n >= 1) return fmtNum(n, 4);
        return fmtNum(n, 6);
    }

    function fmtTime(ms) {
        const d = new Date(ms);
        return d.toTimeString().split(' ')[0];
    }

    function fmtUptime(secs) {
        const s = Math.max(0, Number(secs || 0));
        if (s < 60) return `UP ${s}s`;
        const m = Math.floor(s / 60);
        const rem = s % 60;
        return `UP ${m}m ${rem}s`;
    }

    async function postJson(url, payload) {
        try {
            const res = await fetch(url, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(payload),
            });
            if (res.ok) {
                const snap = await fetch('/api/state').then((r) => r.json());
                renderState(snap);
            }
        } catch (err) {
            console.error('Control action failed:', err);
        }
    }

    function connectWebSocket() {
        const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
        ws = new WebSocket(`${proto}//${window.location.host}/ws`);

        ws.onopen = () => {
            el('ws-status-dot').classList.remove('offline');
            el('ws-status-text').textContent = 'LIVE STREAM';
        };

        ws.onmessage = (ev) => {
            try {
                const payload = JSON.parse(ev.data);
                renderState(payload);
            } catch (e) {
                console.error('Invalid WS JSON:', e);
            }
        };

        ws.onclose = () => {
            el('ws-status-dot').classList.add('offline');
            el('ws-status-text').textContent = 'RECONNECTING';
            setTimeout(connectWebSocket, 1500);
        };
    }

    function renderState(state) {
        latestState = state;
        const { stats, risk, books, funding, wallets, recent_opportunities, recent_executions, pnl_curve } = state;

        // Header tags
        el('exec-mode-tag').textContent = stats.execution_mode === 'live' ? 'LIVE EXECUTION' : 'PAPER MODE';
        el('exec-mode-tag').className = stats.execution_mode === 'live' ? 'tag tag-warning' : 'tag tag-cyan';
        el('feed-mode-tag').textContent = String(stats.feed_mode).replace('_', ' ').toUpperCase();
        el('uptime-tag').textContent = fmtUptime(stats.uptime_secs);

        const pauseBtn = el('btn-pause-toggle');
        pauseBtn.textContent = stats.engine_paused ? 'Resume Engine' : 'Pause Engine';

        // Risk circuit breaker banner & button
        const killBtn = el('btn-kill-switch');
        const banner = el('risk-alert-banner');
        if (risk.circuit_breaker_active) {
            banner.classList.add('visible');
            el('risk-alert-message').textContent = `Circuit Breaker Tripped: ${risk.circuit_breaker_reason || 'Manual halt'}`;
            killBtn.textContent = 'Reset Circuit Breaker';
            killBtn.className = 'btn btn-warning';
            el('kpi-risk-state').textContent = 'HALTED';
            el('kpi-risk-state').className = 'kpi-value text-neg';
        } else {
            banner.classList.remove('visible');
            killBtn.textContent = 'Engage Kill-Switch';
            killBtn.className = 'btn btn-danger';
            el('kpi-risk-state').textContent = stats.engine_paused ? 'PAUSED' : 'ARMED';
            el('kpi-risk-state').className = stats.engine_paused ? 'kpi-value text-warn' : 'kpi-value text-pos';
        }

        // KPIs
        const pnl = Number(stats.cumulative_pnl_usd || 0);
        const pnlEl = el('kpi-pnl');
        pnlEl.textContent = `${pnl >= 0 ? '+' : '-'}$${fmtNum(Math.abs(pnl), 4)}`;
        pnlEl.className = `kpi-value ${pnl > 0 ? 'text-pos' : pnl < 0 ? 'text-neg' : ''}`;

        el('kpi-fees').textContent = `Fees: $${fmtNum(stats.cumulative_fees_usd, 4)}`;
        el('kpi-filled').textContent = stats.trades_filled;
        el('kpi-detected').textContent = `${stats.opportunities_detected} signals scanned`;
        el('kpi-rollbacks').textContent = stats.trades_rolled_back;
        el('kpi-rejections').textContent = `${risk.total_rejected_count} risk blocks`;
        el('kpi-latency').textContent = `${stats.last_latency_us} us`;
        el('kpi-avg-latency').textContent = `Avg: ${stats.avg_latency_us} us`;
        el('kpi-ticks').textContent = Number(stats.market_updates_total).toLocaleString();
        el('kpi-fail-counter').textContent = `Consecutive Fails: ${risk.consecutive_failures} / ${risk.max_consecutive_failures}`;

        // Strategy buttons
        const enabledSet = new Set(stats.enabled_strategies || []);
        ['spatial', 'funding_rate', 'triangular'].forEach((key) => {
            const btnId = key === 'funding_rate' ? 'toggle-funding' : `toggle-${key}`;
            const btn = el(btnId);
            if (btn) {
                btn.classList.toggle('active', enabledSet.has(key));
            }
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
        const tbody = el('tbody-orderbooks');
        if (symbols.length === 0) return;

        let globalMaxSpread = -Infinity;
        let globalBestLabel = '';

        const rowsHtml = symbols.map((sym) => {
            const row = bySymbol.get(sym);
            let minAsk = Infinity;
            let maxBid = -Infinity;
            let minEx = '';
            let maxEx = '';

            const fmtCell = (ex) => {
                const b = row[ex];
                if (!b || !b.bids.length || !b.asks.length) {
                    return '<span class="text-muted">—</span>';
                }
                const bid = Number(b.bids[0].price);
                const ask = Number(b.asks[0].price);
                if (ask < minAsk) { minAsk = ask; minEx = ex; }
                if (bid > maxBid) { maxBid = bid; maxEx = ex; }
                const isLive = b.source === 'live_ws';
                const badge = `<span class="feed-badge ${isLive ? 'live' : ''}">${isLive ? 'LIVE' : 'SIM'}</span>`;
                return `<span class="mono">${fmtPrice(bid)} / ${fmtPrice(ask)}</span> ${badge}`;
            };

            const cBin = fmtCell('binance');
            const cOkx = fmtCell('okx');
            const cByb = fmtCell('bybit');

            let spreadBps = 0;
            if (minAsk < Infinity && maxBid > -Infinity && minAsk > 0) {
                spreadBps = ((maxBid - minAsk) / minAsk) * 10000;
                if (spreadBps > globalMaxSpread && minEx !== maxEx) {
                    globalMaxSpread = spreadBps;
                    globalBestLabel = `${sym}: Buy ${minEx.toUpperCase()} / Sell ${maxEx.toUpperCase()} (${spreadBps >= 0 ? '+' : ''}${spreadBps.toFixed(2)} bps gross)`;
                }
            }

            const cls = spreadBps > 15 ? 'text-pos' : spreadBps > 0 ? 'text-warn' : 'text-muted';
            return `<tr>
                <td class="mono"><strong>${sym}</strong></td>
                <td>${cBin}</td>
                <td>${cOkx}</td>
                <td>${cByb}</td>
                <td class="num-right ${cls}">${spreadBps >= 0 ? '+' : ''}${spreadBps.toFixed(2)} bps</td>
            </tr>`;
        }).join('');

        tbody.innerHTML = rowsHtml;
        if (globalBestLabel) {
            el('best-spread-caption').textContent = globalBestLabel;
        }
    }

    function renderFunding(funding) {
        const tbody = el('tbody-funding');
        if (!funding.length) return;

        tbody.innerHTML = funding.map((f) => {
            const mark = Number(f.mark_price);
            const idx = Number(f.index_price);
            const basisBps = idx > 0 ? ((mark - idx) / idx) * 10000 : 0;
            const rateBps = Number(f.funding_rate) * 10000;
            const apr = Number(f.funding_rate) * 3 * 365 * 100;
            const aprCls = apr >= 25 ? 'text-pos' : apr < 0 ? 'text-neg' : '';

            return `<tr>
                <td><strong>${f.exchange.toUpperCase()}</strong></td>
                <td class="mono">${f.symbol}</td>
                <td class="num-right">${fmtPrice(mark)}</td>
                <td class="num-right">${fmtPrice(idx)}</td>
                <td class="num-right ${basisBps >= 0 ? 'text-pos' : 'text-neg'}">${basisBps >= 0 ? '+' : ''}${basisBps.toFixed(2)}</td>
                <td class="num-right">${rateBps >= 0 ? '+' : ''}${rateBps.toFixed(2)} bps</td>
                <td class="num-right ${aprCls}">${apr >= 0 ? '+' : ''}${apr.toFixed(2)}%</td>
            </tr>`;
        }).join('');
    }

    function renderWallets(wallets) {
        const tbody = el('tbody-wallets');
        if (!wallets.length) return;

        let totalEq = 0;
        tbody.innerHTML = wallets.map((w) => {
            const sb = w.spot_balances || {};
            const perps = Object.entries(w.perp_positions || {});
            const perpText = perps.length
                ? perps.map(([sym, q]) => `<span class="tag tag-warning">${sym}: ${Number(q).toFixed(4)}</span>`).join(' ')
                : '<span class="text-muted">Flat</span>';
            const eq = Number(w.estimated_equity_usd || 0);
            totalEq += eq;

            return `<tr>
                <td><strong>${w.exchange.toUpperCase()}</strong></td>
                <td class="num-right">${fmtNum(sb.USDT || 0, 2)}</td>
                <td class="num-right">${fmtNum(sb.BTC || 0, 4)}</td>
                <td class="num-right">${fmtNum(sb.ETH || 0, 4)}</td>
                <td class="num-right">${fmtNum(sb.SOL || 0, 2)}</td>
                <td>${perpText}</td>
                <td class="num-right">$${fmtNum(eq, 2)}</td>
            </tr>`;
        }).join('');

        el('total-equity-caption').textContent = `Total Equity: $${fmtNum(totalEq, 2)}`;
    }

    function renderPnlChart(points) {
        const svg = el('pnl-svg');
        const w = 600;
        const h = 170;
        const padX = 12;
        const padY = 18;

        el('pnl-points-caption').textContent = `${Math.max(0, points.length - 1)} trades plotted`;

        if (!points || points.length < 2) {
            svg.innerHTML = `
                <line x1="${padX}" y1="${h / 2}" x2="${w - padX}" y2="${h / 2}" stroke="hsl(216,15%,20%)" stroke-dasharray="4 4" />
                <text x="${w / 2}" y="${h / 2 - 8}" fill="hsl(215,12%,48%)" font-size="11" font-family="JetBrains Mono" text-anchor="middle">Awaiting realized trades for equity curve</text>
            `;
            return;
        }

        const vals = points.map((p) => Number(p.cumulative_pnl_usd || 0));
        let minV = Math.min(0, ...vals);
        let maxV = Math.max(0, ...vals);
        if (Math.abs(maxV - minV) < 0.01) {
            maxV += 1;
            minV -= 1;
        }

        const mapX = (i) => padX + (i / (vals.length - 1)) * (w - padX * 2);
        const mapY = (v) => padY + (1 - (v - minV) / (maxV - minV)) * (h - padY * 2);

        const zeroY = mapY(0);
        const coords = vals.map((v, i) => `${mapX(i).toFixed(1)},${mapY(v).toFixed(1)}`);
        const lastVal = vals[vals.length - 1];
        const strokeColor = lastVal >= 0 ? 'hsl(154, 66%, 46%)' : 'hsl(4, 76%, 58%)';
        const fillColor = lastVal >= 0 ? 'hsla(154, 66%, 46%, 0.14)' : 'hsla(4, 76%, 58%, 0.14)';

        const areaPoints = `${mapX(0).toFixed(1)},${zeroY.toFixed(1)} ${coords.join(' ')} ${mapX(vals.length - 1).toFixed(1)},${zeroY.toFixed(1)}`;

        svg.innerHTML = `
            <line x1="${padX}" y1="${zeroY.toFixed(1)}" x2="${w - padX}" y2="${zeroY.toFixed(1)}" stroke="hsl(216,15%,23%)" stroke-dasharray="3 3" />
            <polygon points="${areaPoints}" fill="${fillColor}" />
            <polyline points="${coords.join(' ')}" fill="none" stroke="${strokeColor}" stroke-width="2" stroke-linejoin="round" />
            <text x="${padX}" y="12" fill="hsl(214,14%,68%)" font-size="10" font-family="JetBrains Mono">Max: $${maxV.toFixed(3)}</text>
            <text x="${padX}" y="${h - 4}" fill="hsl(215,12%,48%)" font-size="10" font-family="JetBrains Mono">Min: $${minV.toFixed(3)}</text>
        `;
    }

    function renderExecutions(execs) {
        const tbody = el('tbody-executions');
        if (!execs.length) return;

        const stratLabel = (s) => {
            if (s === 'spatial') return 'SPATIAL';
            if (s === 'funding_rate') return 'FUNDING';
            return 'TRIANGULAR';
        };

        tbody.innerHTML = execs.slice(0, 25).map((ex) => {
            const isFilled = ex.status === 'filled';
            const statusTag = isFilled
                ? '<span class="tag tag-positive">FILLED</span>'
                : '<span class="tag tag-warning">ROLLED BACK</span>';

            const legsHtml = (ex.leg_results || []).map((l) => {
                if (!l.success) {
                    return `<span class="text-neg">✗ ${l.side.toUpperCase()} ${l.exchange.toUpperCase()} ${l.symbol} FAILED (${l.error || 'rejected'})</span>`;
                }
                return `<span>✓ ${l.side.toUpperCase()} ${l.exchange.toUpperCase()} ${Number(l.filled_qty).toFixed(5)} ${l.symbol} (${l.instrument.toUpperCase()}) @ ${fmtPrice(l.avg_fill_price)}</span>`;
            });

            (ex.rollback_results || []).forEach((rb) => {
                legsHtml.push(`<span class="text-warn">↺ UNWIND ${rb.side.toUpperCase()} ${rb.exchange.toUpperCase()} ${Number(rb.filled_qty).toFixed(5)} ${rb.symbol} @ ${fmtPrice(rb.avg_fill_price)}</span>`);
            });

            const pnl = Number(ex.realized_pnl_usd || 0);
            const pnlCls = pnl >= 0 ? 'text-pos' : 'text-neg';

            return `<tr>
                <td class="mono text-muted">${fmtTime(ex.timestamp_ms)}</td>
                <td><span class="tag">${stratLabel(ex.strategy)}</span></td>
                <td>${statusTag}</td>
                <td><div class="legs-inline">${legsHtml.join('')}</div></td>
                <td class="num-right">${ex.total_latency_us} us</td>
                <td class="num-right ${pnlCls}">${pnl >= 0 ? '+' : '-'}$${fmtNum(Math.abs(pnl), 4)}</td>
            </tr>`;
        }).join('');
    }

    function renderSignalsAndRisk(opps, rejections) {
        const tbody = el('tbody-signals');
        const combined = [];

        opps.slice(0, 15).forEach((o) => {
            combined.push({
                ts: o.detected_at_ms,
                badge: `<span class="tag tag-cyan">${o.strategy.toUpperCase()}</span>`,
                text: o.summary,
                edge: `+${Number(o.net_edge_bps).toFixed(2)} bps`,
                cls: 'text-pos',
            });
        });

        rejections.slice(0, 10).forEach((r) => {
            combined.push({
                ts: r.timestamp_ms,
                badge: '<span class="tag tag-negative">RISK BLOCK</span>',
                text: r.reason,
                edge: 'BLOCKED',
                cls: 'text-neg',
            });
        });

        combined.sort((a, b) => b.ts - a.ts);
        if (!combined.length) return;

        tbody.innerHTML = combined.slice(0, 22).map((item) => `
            <tr>
                <td class="mono text-muted">${fmtTime(item.ts)}</td>
                <td>${item.badge}</td>
                <td style="white-space: normal; max-width: 360px;">${item.text}</td>
                <td class="num-right ${item.cls}">${item.edge}</td>
            </tr>
        `).join('');
    }

    // Wire interactive controls
    el('btn-pause-toggle').addEventListener('click', () => {
        const nextPaused = latestState ? !latestState.stats.engine_paused : true;
        postJson('/api/control/pause', { paused: nextPaused });
    });

    el('btn-kill-switch').addEventListener('click', () => {
        const active = latestState && latestState.risk.circuit_breaker_active;
        postJson('/api/control/circuit-breaker', {
            action: active ? 'reset' : 'trip',
            reason: 'Operator manual kill-switch engaged via Web Terminal',
        });
    });

    el('btn-banner-reset').addEventListener('click', () => {
        postJson('/api/control/circuit-breaker', { action: 'reset' });
    });

    ['toggle-spatial', 'toggle-funding', 'toggle-triangular'].forEach((id) => {
        const btn = el(id);
        btn.addEventListener('click', () => {
            const strat = btn.getAttribute('data-strategy');
            const currentlyActive = btn.classList.contains('active');
            postJson('/api/control/strategy', {
                strategy: strat,
                enabled: !currentlyActive,
            });
        });
    });

    el('btn-sim-spatial').addEventListener('click', () => postJson('/api/sim/inject', { scenario: 'spatial' }));
    el('btn-sim-funding').addEventListener('click', () => postJson('/api/sim/inject', { scenario: 'funding' }));
    el('btn-sim-triangular').addEventListener('click', () => postJson('/api/sim/inject', { scenario: 'triangular' }));
    el('btn-sim-rollback').addEventListener('click', () => postJson('/api/sim/inject', { scenario: 'rollback' }));

    // Initial state fetch + WebSocket stream
    fetch('/api/state')
        .then((r) => r.json())
        .then(renderState)
        .catch(() => {});
    connectWebSocket();
})();
