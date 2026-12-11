#!/usr/bin/env python3
"""
ArbitrageOS 离线机器学习量化训练流水线 (Walk-Forward LightGBM)
读取本地嵌入式列式 Parquet 特征库 (features_*.parquet)，按严格时间先后 70%/30% 切分训练与密封盲测集，
预测扣除真实双边永续手续费与盘口点差后的 15 分钟净收益，并输出盲测体检报告与轻量 JSON 模型文件。

依赖安装: pip install pyarrow pandas lightgbm scikit-learn
运行示例: python3 scripts/train_quant_lightgbm.py --dir ./data/feature_store --out ./data/quant_lgbm_model.json
"""

import argparse
import glob
import json
import os
import sys

FEATURE_COLS = [
    "spread_bps",
    "obi_top1",
    "obi_top5",
    "obi_top10",
    "book_pressure_bps",
    "depth_top5_usd_log",
    "ret_15s_bps",
    "ret_1m_bps",
    "ret_5m_bps",
    "ret_15m_bps",
    "realized_vol_5m_bps",
    "zscore_5m",
    "xs_momentum_rank",
    "lead_lag_div_bps",
    "spot_perp_basis_bps",
    "funding_rate_bps",
    "cross_funding_spread_bps",
]


def load_parquet_dataset(feature_dir: str):
    import pandas as pd

    paths = sorted(glob.glob(os.path.join(feature_dir, "features_*.parquet")))
    if not paths:
        raise FileNotFoundError(f"未在 {feature_dir} 找到任何 features_*.parquet 特征样本文件")
    frames = [pd.read_parquet(p) for p in paths]
    df = pd.concat(frames, ignore_index=True)
    df = df.sort_values("timestamp_ms").reset_index(drop=True)
    return df, len(paths)


def evaluate_out_of_sample(test_df, pred_long, pred_short, threshold_bps: float):
    trades_bps = []
    for i in range(len(test_df)):
        if pred_long[i] >= threshold_bps and pred_long[i] >= pred_short[i]:
            trades_bps.append(float(test_df["net_long_15m_bps"].iloc[i]))
        elif pred_short[i] >= threshold_bps:
            trades_bps.append(float(test_df["net_short_15m_bps"].iloc[i]))

    if not trades_bps:
        return {"trades": 0, "win_rate_pct": 0.0, "avg_net_bps": 0.0, "cum_net_bps": 0.0, "max_dd_bps": 0.0}

    wins = sum(1 for x in trades_bps if x > 0.0)
    cum = 0.0
    peak = 0.0
    max_dd = 0.0
    for r in trades_bps:
        cum += r
        peak = max(peak, cum)
        max_dd = max(max_dd, peak - cum)

    return {
        "trades": len(trades_bps),
        "win_rate_pct": round((wins / len(trades_bps)) * 100.0, 2),
        "avg_net_bps": round(cum / len(trades_bps), 2),
        "cum_net_bps": round(cum, 2),
        "max_dd_bps": round(max_dd, 2),
    }


def main():
    parser = argparse.ArgumentParser(description="ArbitrageOS Walk-Forward LightGBM Trainer")
    parser.add_argument("--dir", default="./data/feature_store", help="列式 Parquet 特征目录")
    parser.add_argument("--out", default="./data/quant_lgbm_model.json", help="导出模型 JSON 路径")
    parser.add_argument("--min-pred-bps", type=float, default=6.0, help="触发开仓的最低预测净收益阈值 (bps)")
    args = parser.parse_args()

    try:
        import lightgbm as lgb
    except ImportError:
        print("请先安装训练依赖: pip install pyarrow pandas lightgbm scikit-learn", file=sys.stderr)
        sys.exit(1)

    df, file_cnt = load_parquet_dataset(args.dir)
    if len(df) < 500:
        print(f"当前样本数 ({len(df)} 行) 尚不足 500 行，建议继续运行积累样本后再训练。")
        sys.exit(0)

    # 严格按时间 70% 训练 + 30% 密封样本外盲测，中间留出 15 分钟隔离带防止标签重叠泄漏
    split_idx = int(len(df) * 0.70)
    split_ts = int(df["timestamp_ms"].iloc[split_idx])
    train_df = df.iloc[:split_idx]
    test_df = df[df["timestamp_ms"] >= split_ts + 900_000].reset_index(drop=True)
    if len(test_df) < 100:
        test_df = df.iloc[split_idx:].reset_index(drop=True)

    params = {
        "objective": "regression",
        "metric": "l2",
        "learning_rate": 0.03,
        "num_leaves": 15,
        "min_child_samples": 40,
        "feature_fraction": 0.8,
        "bagging_fraction": 0.8,
        "bagging_freq": 1,
        "reg_alpha": 1.0,
        "reg_lambda": 2.0,
        "verbose": -1,
    }

    dtrain_long = lgb.Dataset(train_df[FEATURE_COLS], label=train_df["net_long_15m_bps"])
    dtrain_short = lgb.Dataset(train_df[FEATURE_COLS], label=train_df["net_short_15m_bps"])
    model_long = lgb.train(params, dtrain_long, num_boost_round=160)
    model_short = lgb.train(params, dtrain_short, num_boost_round=160)

    pred_long = model_long.predict(test_df[FEATURE_COLS])
    pred_short = model_short.predict(test_df[FEATURE_COLS])
    report = evaluate_out_of_sample(test_df, pred_long, pred_short, args.min_pred_bps)

    importances = sorted(
        zip(FEATURE_COLS, model_long.feature_importance(importance_type="gain")),
        key=lambda x: x[1],
        reverse=True,
    )

    print(f"=== ArbitrageOS LightGBM 样本外密封盲测报告 ({file_cnt} 个 Parquet 文件, 总计 {len(df)} 行) ===")
    print(f"训练集: {len(train_df)} 行 | 隔离后盲测集: {len(test_df)} 行")
    print(f"触发模拟交易笔数 : {report['trades']} 笔")
    print(f"扣费后样本外胜率 : {report['win_rate_pct']}%")
    print(f"单笔平均扣费净利 : {report['avg_net_bps']:+.2f} bps")
    print(f"累计盲测扣费净利 : {report['cum_net_bps']:+.2f} bps (最大回撤 {report['max_dd_bps']:.2f} bps)")
    print("Top-5 核心有效特征:", [(k, round(float(v), 1)) for k, v in importances[:5]])

    payload = {
        "schema_version": 1,
        "feature_columns": FEATURE_COLS,
        "min_pred_bps": args.min_pred_bps,
        "out_of_sample_report": report,
        "long_model": model_long.dump_model(),
        "short_model": model_short.dump_model(),
    }
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(payload, f)
    print(f"已导出模型权重与盲测报告至: {args.out}")


if __name__ == "__main__":
    main()
