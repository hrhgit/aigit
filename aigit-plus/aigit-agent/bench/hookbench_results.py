"""Aggregation and comparison of hookbench rounds."""

import json
import os

from hookbench_common import BASE_METRICS
from hookbench_procs import diff_procs
from hookbench_run import run_entry, stats
from hookbench_subagent import SUBAGENT_METRICS


def active_metrics(subagent):
    return BASE_METRICS + (SUBAGENT_METRICS if subagent else ())


def compare_rows(current, baseline, metric_keys):
    diffs = []
    for cur, base in zip(current, baseline):
        entry = {'files': cur['files'], 'words': cur['words']}
        for metric in metric_keys:
            c, b = cur[metric], base[metric]
            med_d, p95_d = round(c['median_ms'] - b['median_ms'], 1), round(c['p95_ms'] - b['p95_ms'], 1)
            entry[metric] = {
                'median_ms_diff': med_d, 'median_pct': round((med_d / b['median_ms']) * 100.0, 1) if b['median_ms'] else None,
                'p95_ms_diff': p95_d, 'p95_pct': round((p95_d / b['p95_ms']) * 100.0, 1) if b['p95_ms'] else None,
                'procs_diff': diff_procs(c['procs'], b['procs']),
            }
        diffs.append(entry)
    return diffs


def aggregate_rounds(round_rows_list, round_raw_list, metric_keys, subagent):
    if len(round_rows_list) == 1:
        return round_rows_list[0]
    agg = []
    for idx in range(len(round_rows_list[0])):
        first = round_rows_list[0][idx]
        row = {'files': first['files'], 'words': first['words']}
        for metric in metric_keys:
            all_xs = [x for r_raw in round_raw_list for x in r_raw[idx][metric]]
            r_meds = [r_rows[idx][metric]['median_ms'] for r_rows in round_rows_list]
            procs_all = [r_rows[idx][metric]['procs'] for r_rows in round_rows_list]
            procs = dict(procs_all[0])
            consistent = all(p == procs_all[0] for p in procs_all)
            procs['consistent_across_rounds'] = consistent
            if not consistent:
                procs['round_values'] = [
                    {k: p.get(k) for k in ('available', 'aigit_agent', 'extra_base', 'aigit', 'git', 'total')}
                    for p in procs_all
                ]
            sc = first[metric].get('short_circuit_check')
            row[metric] = stats(all_xs, procs, short_circuit_check=sc, round_medians=r_meds)
        if subagent:
            row['subagent_parity_check'] = first['subagent_parity_check']
        agg.append(row)
    return agg


def run_mode(root, mode_label, git_mode, current, baseline, runtimes, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args):
    mkeys = active_metrics(args.subagent)
    cur_rr, cur_raw, base_rr, base_raw, orders = [], [], [], [], []
    for r in range(args.rounds):
        rroot = os.path.join(root, f'mode-{mode_label}-r{r}')
        os.makedirs(rroot, exist_ok=True)
        order = ['current'] if baseline is None else (['baseline', 'current'] if (args.order == 'alternate' and r % 2 == 1) else ['current', 'baseline'])
        orders.append(order)
        res_map = {}
        for side in order:
            spec = current if side == 'current' else baseline
            res_map[side] = run_entry(rroot, spec, runtimes[side], sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args.reps, args.warmup, subagent=args.subagent, git_mode=git_mode)
        cur_rr.append(res_map['current'][0])
        cur_raw.append(res_map['current'][1])
        if baseline is not None:
            base_rr.append(res_map['baseline'][0])
            base_raw.append(res_map['baseline'][1])
    agg_cur = aggregate_rounds(cur_rr, cur_raw, mkeys, args.subagent)
    out = {'git_mode': mode_label, 'rounds': args.rounds, 'order': args.order, 'round_orders': orders, 'rows': agg_cur}
    if args.rounds > 1:
        out['per_round'] = [{'round': i + 1, 'order': orders[i], 'rows': cur_rr[i]} for i in range(args.rounds)]
    if baseline is not None:
        agg_base = aggregate_rounds(base_rr, base_raw, mkeys, args.subagent)
        cmp_obj = {'bin_dir': baseline['bin_dir'], 'host': baseline['host'], 'entry': entry_display(baseline), 'rows': agg_base, 'delta': compare_rows(agg_cur, agg_base, mkeys)}
        if baseline.get('legacy_builtin'):
            cmp_obj['legacy_builtin'] = True
        if baseline['program']:
            cmp_obj['program'] = baseline['program']
        if args.rounds > 1:
            cmp_obj['per_round'] = [{'round': i + 1, 'order': orders[i], 'rows': base_rr[i]} for i in range(args.rounds)]
        out['compare'] = cmp_obj
    return out


def entry_display(spec):
    return spec['entry'] if spec['entry'] is not None else f'{spec["program"]} hook {{event}}'


def write_report(path, obj):
    os.makedirs(os.path.dirname(os.path.abspath(path)) or '.', exist_ok=True)
    with open(path, 'w', encoding='utf-8') as fh:
        json.dump(obj, fh, indent=1, ensure_ascii=False)
