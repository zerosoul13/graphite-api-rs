#!/usr/bin/env python3
"""Regenerate the graphite-web 1.1.10 oracle parity fixture.

This harness loads the pinned graphite-web 1.1.10 `render/functions.py` and
`render/datalib.py` directly (stubbing Django/cairo/STORE dependencies that are
unused by pure function evaluation) and executes the same target expressions
that `crates/api/tests/oracle_function_parity.rs` evaluates through the Rust
evaluator. `maxDataPoints` cases apply graphite-web's `renderViewJson`
consolidation to the oracle result.

Usage (tested with a Python environment that has six/pyparsing/pytz/pyyaml):

    GRAPHITE_WEB_ROOT=/path/to/graphite-web-6d5d845 \
      python3 scripts/oracle_parity.py --out fixtures/oracle/functions.json

The checked-in fixture was generated from graphite-web 1.1.10
(6d5d845303eba9d1a2feeec58176420543374991).
"""

import argparse
import fnmatch
import json
import os
import sys
import types
import math
from datetime import datetime, timedelta, timezone

parser = argparse.ArgumentParser(
    description="Generate the graphite-web 1.1.10 oracle function parity fixture."
)
parser.add_argument(
    "--graphite-web-root",
    default=os.environ.get("GRAPHITE_WEB_ROOT", ""),
    help="path to graphite-web 1.1.10 source root or webapp directory",
)
parser.add_argument(
    "--out",
    default=os.path.join(
        os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
        "fixtures/oracle/functions.json",
    ),
    help="output fixture path",
)
args = parser.parse_args()
if not args.graphite_web_root:
    raise SystemExit("Set GRAPHITE_WEB_ROOT or pass --graphite-web-root")
root = os.path.abspath(args.graphite_web_root)
GW = root if os.path.isdir(os.path.join(root, "graphite")) else os.path.join(root, "webapp")

# --- stubs ---
django = types.ModuleType("django")
conf = types.ModuleType("django.conf")
class _Settings:
    DEFAULT_XFILES_FACTOR = 0
    FUNCTION_PLUGINS = []
    TIME_ZONE = "UTC"
    STORAGE_DIR = "/tmp"
    USE_TZ = False
    def __getattr__(self, name):
        return 0
conf.settings = _Settings()
django.conf = conf
django_http = types.ModuleType("django.http")
class HttpResponseBadRequest(Exception):
    pass
django_http.HttpResponseBadRequest = HttpResponseBadRequest
django.http = django_http
django_utils = types.ModuleType("django.utils")
django_tz = types.ModuleType("django.utils.timezone")
def make_aware(dt, tz=None):
    return dt.replace(tzinfo=tz) if tz and dt.tzinfo is None else dt
django_tz.make_aware = make_aware
django_utils.timezone = django_tz
django.utils = django_utils
sys.modules["django"] = django
sys.modules["django.conf"] = conf
sys.modules["django.http"] = django_http
sys.modules["django.utils"] = django_utils
sys.modules["django.utils.timezone"] = django_tz

imp = types.ModuleType("imp")
sys.modules["imp"] = imp

# graphite logger
g_logger = types.ModuleType("graphite.logger")
class _Log:
    def __getattr__(self, name):
        return lambda *a, **k: None
g_logger.log = _Log()
sys.modules["graphite.logger"] = g_logger

# graphite errors
g_errors = types.ModuleType("graphite.errors")
class NormalizeEmptyResultError(Exception): pass
class InputParameterError(ValueError):
    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.context = {}
g_errors.NormalizeEmptyResultError = NormalizeEmptyResultError
g_errors.InputParameterError = InputParameterError
sys.modules["graphite.errors"] = g_errors

g_compat = types.ModuleType("graphite.compat")
class HttpResponse: pass
g_compat.HttpResponse = HttpResponse
sys.modules["graphite.compat"] = g_compat

g_events = types.ModuleType("graphite.events")
g_models = types.ModuleType("graphite.events.models")
g_events.models = g_models
sys.modules["graphite.events"] = g_events
sys.modules["graphite.events.models"] = g_models

g_storage = types.ModuleType("graphite.storage")
g_storage.STORE = None
sys.modules["graphite.storage"] = g_storage

# graphite.util minimal
g_util = types.ModuleType("graphite.util")
def epoch(dt):
    if isinstance(dt, (int, float)):
        return dt
    return int(dt.timestamp())
def epoch_to_dt(timestamp):
    from datetime import datetime, timezone
    return datetime.fromtimestamp(timestamp, timezone.utc)
def timebounds(requestContext):
    return (epoch(requestContext["startTime"]), epoch(requestContext["endTime"]), epoch(requestContext.get("now", requestContext["endTime"])))
def timestamp(dt):
    return epoch(dt)
def deltaseconds(delta):
    return delta.total_seconds() if hasattr(delta, "total_seconds") else delta
def logtime(f):
    return f
g_util.epoch = epoch
g_util.epoch_to_dt = epoch_to_dt
g_util.timebounds = timebounds
g_util.timestamp = timestamp
g_util.deltaseconds = deltaseconds
g_util.logtime = logtime
sys.modules["graphite.util"] = g_util

# graphite.functions stub with safe/aggfuncs
def _safeSum(values):
    vals = [v for v in values if v is not None]
    return sum(vals) if vals else None
def _safeDiff(values):
    vals = [v for v in values if v is not None]
    if not vals: return None
    return vals[0] - sum(vals[1:])
def _safeDiv(a, b):
    if a is None or b in (0, None): return None
    return a / b
def _safeMul(*factors):
    if None in factors: return None
    product = 1.0
    for f in factors: product *= float(f)
    return product
def _safePow(a, b):
    if a is None or b is None: return None
    try: return math.pow(a, b)
    except (ValueError, OverflowError): return None
def _safeLen(values): return len([v for v in values if v is not None])
def _safeAvg(values): return _safeDiv(_safeSum(values), _safeLen(values))
def _safeStdDev(values):
    vals = [v for v in values if v is not None]
    if not vals: return None
    avg = sum(vals)/len(vals)
    return math.sqrt(sum((v-avg)**2 for v in vals)/len(vals))
def _safeLast(values):
    for v in reversed(values):
        if v is not None: return v
def _safeMedian(values):
    vals = sorted(v for v in values if v is not None)
    if not vals: return None
    n = len(vals)
    return vals[n//2] if n % 2 else (vals[n//2 - 1] + vals[n//2]) / 2
def _safeAbs(v): return None if v is None else abs(v)
def _safeAvgZero(values):
    return sum(v or 0 for v in values)/len(values) if values else None
def _safeSubtract(a, b): return None if a is None or b is None else a - b
def _safeRange(row): return _safeSubtract(max((v for v in row if v is not None), default=None), min((v for v in row if v is not None), default=None))
g_functions = types.ModuleType("graphite.functions")
def _safeMin(values, default=None):
    vals = [v for v in values if v is not None]
    return min(vals) if vals else default
def _safeMax(values, default=None):
    vals = [v for v in values if v is not None]
    return max(vals) if vals else default
g_safe = types.ModuleType("graphite.functions.safe")
for name, fn in {
    "safeSum": _safeSum, "safeDiff": _safeDiff, "safeDiv": _safeDiv, "safeMul": _safeMul,
    "safePow": _safePow, "safeLen": _safeLen, "safeAvg": _safeAvg, "safeStdDev": _safeStdDev,
    "safeLast": _safeLast, "safeMedian": _safeMedian, "safeAbs": _safeAbs,
    "safeAvgZero": _safeAvgZero, "safeSubtract": _safeSubtract,
    "safeMin": _safeMin, "safeMax": _safeMax}.items():
    setattr(g_safe, name, fn)
g_functions.safe = g_safe
class _Param:
    def __init__(self, *a, **k): pass
class _ParamTypeAggFunc:
    @staticmethod
    def getAllValidAggFuncs(): return ["average", "sum", "min", "max", "median", "range", "count", "multiply", "last", "stddev", "diff", "avg_zero"]
    @staticmethod
    def getAllValidAggFuncNames(): return ["average", "sum", "min", "max", "median", "range", "count", "multiply", "last", "stddev", "diff", "avg_zero"]
class _SeriesFunction:
    pass
class _Any:
    def __getattr__(self, name): return lambda *a, **k: None
class _Meta(type):
    def __getattr__(cls, name): return _Any()
class _ParamTypes(metaclass=_Meta):
    pass
aggfuncs = {
    "average": _safeAvg, "avg": _safeAvg, "avg_zero": _safeAvgZero, "median": _safeMedian,
    "sum": _safeSum, "min": _safeMin, "max": _safeMax,
    "diff": _safeDiff, "stddev": _safeStdDev, "count": _safeLen, "range": _safeRange,
    "multiply": lambda row: _safeMul(*row), "last": _safeLast,
}
aggfuncs.update({"rangeOf": aggfuncs["range"], "total": aggfuncs["sum"], "current": aggfuncs["last"]})
def getAggFunc(func, rawFunc=None):
    if func in aggfuncs: return aggfuncs[func]
    raise InputParameterError("Unsupported aggregation function: %s" % (rawFunc or func))
g_functions.Param = _Param
g_functions.ParamTypes = _ParamTypes
g_functions.ParamTypeAggFunc = _ParamTypeAggFunc
g_functions.SeriesFunction = _SeriesFunction
g_functions.getAggFunc = getAggFunc
sys.modules["graphite.functions"] = g_functions
sys.modules["graphite.functions.safe"] = g_safe

# graphite.render.evaluator stub
g_eval = types.ModuleType("graphite.render.evaluator")
def evaluateTarget(requestContext, target, data_store=None):
    return _evaluate_hook(requestContext, target)
def _evaluate_hook(requestContext, target):
    raise RuntimeError("evaluateTarget hook not installed: " + str(target))
g_eval.evaluateTarget = evaluateTarget
g_eval._evaluate_hook = _evaluate_hook
sys.modules["graphite.render.evaluator"] = g_eval

# glyph stub
g_glyph = types.ModuleType("graphite.render.glyph")
g_glyph.format_units = lambda x, system=None, units=None: (x, "")
sys.modules["graphite.render.glyph"] = g_glyph

sys.path.insert(0, GW)
import graphite.render.datalib as datalib
import graphite.render.attime as attime
import graphite.render.functions as functions
from graphite.render.datalib import TimeSeries
f = functions

# wire evaluateTarget hook to module global we can assign
def set_evaluate_hook(fn):
    g_eval._evaluate_hook = fn
    functions.evaluateTarget = fn




BASE = 1700000040
STEP = 60
DATA_START = BASE - 120
FROM = BASE - 60
UNTIL = BASE + 300
TZ = timezone.utc

# 8 samples at BASE-120, BASE-60, BASE, ..., BASE+300
METRICS = {
    "metric.a": [10, 20, 1, 2, 3, 4, 5, 6],
    "metric.b": [5, 7, 10, None, 30, 40, None, 60],
    "metric.c": [3, 1, -2, 0, 2, 4, None, -6],
    "metric.d": [0.111, 0.222, 1.2345, 2.3456, 3.4567, 4.5678, 5.6789, 6.789],
    "host1.cpu.user": [4, 6, 10, 12, 14, 16, 18, 20],
    "host2.cpu.user": [1, 2, 2, 4, 6, 8, 10, 12],
    "host3.cpu.user": [20, 20, 30, 30, 30, 30, 30, 30],
    "server1.cpu": [1, 1, 1, 1, 1, 1, 1, 1],
    "server2.cpu": [2, 2, 2, 2, 2, 2, 2, 2],
    "server10.cpu": [10, 10, 10, 10, 10, 10, 10, 10],
    "servers.web1.cpu.user": [1, 2, 1, 2, 3, 4, 5, 6],
    "servers.web1.cpu.system": [2, 3, 2, 3, 4, 5, 6, 7],
    "servers.web2.cpu.user": [10, 20, 10, 20, 30, 40, 50, 60],
    "servers.web2.cpu.system": [20, 30, 20, 30, 40, 50, 60, 70],
    "cluster.a.cpu.user": [1, 1, 1, 1, 1, 1, 1, 1],
    "cluster.a.cpu.system": [2, 2, 2, 2, 2, 2, 2, 2],
    "cluster.b.cpu.user": [3, 3, 3, 3, 3, 3, 3, 3],
    "cluster.b.cpu.system": [4, 4, 4, 4, 4, 4, 4, 4],
}

def expand_braces(pattern):
    if '{' not in pattern:
        return [pattern]
    open_i = pattern.find('{')
    close_i = pattern.find('}', open_i)
    if close_i < 0:
        return [pattern]
    prefix = pattern[:open_i]
    body = pattern[open_i+1:close_i]
    suffix = pattern[close_i+1:]
    out = []
    for alt in body.split(','):
        out.extend(expand_braces(prefix + alt + suffix))
    return out

def match_pattern(pattern, name):
    if '{' in pattern or '*' in pattern or '?' in pattern or '[' in pattern:
        for expanded in expand_braces(pattern):
            p = expanded.split('.')
            t = name.split('.')
            if len(p) != len(t):
                continue
            if all(fnmatch.fnmatchcase(seg, pat) for pat, seg in zip(p, t)):
                return True
        return False
    return pattern == name

def names_for(pattern):
    return sorted(n for n in METRICS if match_pattern(pattern, n))

def oracle_series(pattern, from_ts=FROM, until_ts=UNTIL):
    result = []
    for name in names_for(pattern):
        vals = METRICS[name]
        pts = {}
        for i, v in enumerate(vals):
            ts = DATA_START + i * STEP
            if v is not None:
                pts[ts] = v
        in_window = [(ts, v) for ts, v in pts.items() if ts > from_ts and ts <= until_ts]
        if not in_window:
            continue
        start = min(ts for ts, _ in in_window)
        count = (until_ts - start) // STEP + 1
        grid = [pts.get(start + i * STEP) for i in range(count)]
        s = TimeSeries(name, start, start + count * STEP, STEP, grid)
        s.pathExpression = pattern
        result.append(s)
    return result

def whisper_fetch_series(pattern, from_ts, until_ts):
    """Emulate Whisper fetch grid: start at first aligned slot strictly after from."""
    result = []
    start = from_ts - (from_ts % STEP) + STEP
    end = until_ts - (until_ts % STEP) + STEP
    count = (end - start) // STEP
    for name in names_for(pattern):
        vals = METRICS[name]
        pts = {}
        for i, v in enumerate(vals):
            ts = DATA_START + i * STEP
            if v is not None:
                pts[ts] = v
        if not pts:
            continue
        grid = [pts.get(start + i * STEP) for i in range(count)]
        if all(v is None for v in grid):
            continue
        s = TimeSeries(name, start, end, STEP, grid)
        s.pathExpression = pattern
        result.append(s)
    return result

def one(pattern):
    series = oracle_series(pattern)
    assert len(series) == 1, (pattern, len(series))
    return series

def ctx():
    c = {
        'startTime': datetime.fromtimestamp(FROM, tz=TZ),
        'endTime': datetime.fromtimestamp(UNTIL, tz=TZ),
        'now': datetime.fromtimestamp(UNTIL, tz=TZ),
        'xFilesFactor': 0,
        'prefetch': {},
    }
    return c

# EvaluateTarget hook for moving window preview fetches.
def hook_preview(request_context, target):
    from_ts = int(request_context['startTime'].timestamp())
    until_ts = int(request_context['endTime'].timestamp())
    return whisper_fetch_series(str(target), from_ts, until_ts)

def call_with_preview(target_metric, fn, window_size, *extra, xff=None):
    c = ctx()
    c['args'] = [target_metric]
    original_series = oracle_series(target_metric)
    args = [original_series, window_size]
    if extra:
        args.extend(extra)
    elif xff is not None:
        args.append(xff)
    return fn(c, *args)

def ser_out(s):
    values = []
    for v in list(s):
        if v is None or (isinstance(v, float) and (math.isnan(v) or math.isinf(v))):
            values.append(None)
        else:
            values.append(float(v))
    return {
        'name': s.name,
        'start': int(s.start),
        'step': int(s.step),
        'values': values,
    }

def mdp_datapoints(series_list, maxdp, global_start, global_end):
    out = []
    for s in series_list:
        s = TimeSeries(s.name, s.start, s.end, s.step, list(s), consolidate=s.consolidationFunc)
        if maxdp == 1:
            if len(s) == 0:
                out.append({'name': s.name, 'datapoints': []})
                continue
            s.consolidate(len(s))
        else:
            n = (global_end - global_start) / s.step
            if maxdp < n:
                vpp = math.ceil(n / maxdp)
                spp = int(vpp * s.step)
                nudge = spp + (s.start % s.step) - (s.start % spp)
                s.start += nudge
                lose = int(nudge / s.step)
                for _ in range(1, lose):
                    del s[0]
                s.consolidate(vpp)
        dpts = []
        for v, ts in s.datapoints():
            if v is None or (isinstance(v, float) and (math.isnan(v) or math.isinf(v))):
                dpts.append([None, int(ts)])
            else:
                dpts.append([float(v), int(ts)])
        out.append({'name': s.name, 'datapoints': dpts})
    return out

CASES = []
def add(name, target, result):
    if isinstance(result, TimeSeries):
        result = [result]
    CASES.append({
        'name': name,
        'target': target,
        'expected': [ser_out(s) for s in result],
    })

def add_mdp(name, targets, maxdp):
    all_series = []
    c = ctx()
    for target, thunk in targets:
        result = thunk()
        if isinstance(result, TimeSeries):
            result = [result]
        all_series.extend(result)
    gstart = min(s.start for s in all_series)
    gend = max(s.end for s in all_series)
    CASES.append({
        'name': name,
        'targets': [t for t, _ in targets],
        'maxDataPoints': maxdp,
        'expected_datapoints': mdp_datapoints(all_series, maxdp, gstart, gend),
    })

f.evaluateTarget = hook_preview

# --- Alias transforms ---
add('aliasSub-regex', 'aliasSub(metric.a,"\\\\.a$",".renamed")',
    f.aliasSub(ctx(), one('metric.a'), r'\.a$', '.renamed'))
add('aliasSub-backref', 'aliasSub(host1.cpu.user,"host(\\\\d+)","server\\\\1")',
    f.aliasSub(ctx(), one('host1.cpu.user'), r'host(\d+)', r'server\1'))
add('aliasByMetric', 'aliasByMetric(host1.cpu.user)',
    f.aliasByMetric(ctx(), one('host1.cpu.user')))
add('substr-range', 'substr(host1.cpu.user,1,3)',
    f.substr(ctx(), one('host1.cpu.user'), 1, 3))
add('substr-negative', 'substr(host1.cpu.user,-2)',
    f.substr(ctx(), one('host1.cpu.user'), -2))
add('alias-substr-nested', 'aliasSub(sumSeries(metric.a,metric.b),"^sumSeries","agg")',
    f.aliasSub(ctx(), f.sumSeries(ctx(), oracle_series('metric.a'), oracle_series('metric.b')), '^sumSeries', 'agg'))
add('sum-aliasByMetric-path-expr', 'sumSeries(aliasByMetric(host1.cpu.user),metric.a)',
    f.sumSeries(ctx(), f.aliasByMetric(ctx(), one('host1.cpu.user')), one('metric.a')))

# --- Transforms ---
add('scaleToSeconds-120', 'scaleToSeconds(metric.a,120)',
    f.scaleToSeconds(ctx(), one('metric.a'), 120))
add('scaleToSeconds-30', 'scaleToSeconds(metric.a,30)',
    f.scaleToSeconds(ctx(), one('metric.a'), 30))
add('perSecond-a', 'perSecond(metric.a)', f.perSecond(ctx(), one('metric.a')))
add('perSecond-c-gaps', 'perSecond(metric.c)', f.perSecond(ctx(), one('metric.c')))
add('offsetToZero', 'offsetToZero(metric.c)', f.offsetToZero(ctx(), one('metric.c')))
add('pow', 'pow(metric.a,2)', f.pow(ctx(), one('metric.a'), 2))
add('squareRoot', 'squareRoot(metric.a)', f.squareRoot(ctx(), one('metric.a')))
add('invert', 'invert(metric.a)', f.invert(ctx(), one('metric.a')))
add('absolute', 'absolute(metric.c)', f.absolute(ctx(), one('metric.c')))
add('log-base2', 'log(metric.a,2)', f.logarithm(ctx(), one('metric.a'), 2))
add('log-default', 'log(metric.a)', f.logarithm(ctx(), one('metric.a')))
add('logarithm-alias', 'logarithm(metric.a,2)', f.logarithm(ctx(), one('metric.a'), 2))
add('round-default', 'round(metric.d)', f.roundFunction(ctx(), one('metric.d')))
add('round-precision', 'round(metric.d,2)', f.roundFunction(ctx(), one('metric.d'), 2))
add('integral', 'integral(metric.b)', f.integral(ctx(), one('metric.b')))
add('delay-positive', 'delay(metric.a,2)', f.delay(ctx(), one('metric.a'), 2))
add('delay-negative', 'delay(metric.a,-1)', f.delay(ctx(), one('metric.a'), -1))
add('interpolate', 'interpolate(metric.b)', f.interpolate(ctx(), one('metric.b')))
add('interpolate-limit', 'interpolate(metric.b,0)', f.interpolate(ctx(), one('metric.b'), 0))
add('changed', 'changed(metric.b)', f.changed(ctx(), one('metric.b')))
add('isNonNull', 'isNonNull(metric.b)', f.isNonNull(ctx(), one('metric.b')))
add('transformNull-ref-present', 'transformNull(metric.b,-1,metric.a)',
    f.transformNull(ctx(), one('metric.b'), -1, one('metric.a')))
add('transformNull-ref-gap', 'transformNull(metric.b,-1,metric.b)',
    f.transformNull(ctx(), one('metric.b'), -1, one('metric.b')))
add('consolidateBy', 'consolidateBy(metric.a,"sum")', f.consolidateBy(ctx(), one('metric.a'), 'sum'))
add('cumulative', 'cumulative(metric.a)', f.cumulative(ctx(), one('metric.a')))

# --- Moving window functions ---
add('movingSum-2', 'movingSum(metric.a,2)', call_with_preview('metric.a', f.movingSum, 2))
add('movingMin-2', 'movingMin(metric.a,2)', call_with_preview('metric.a', f.movingMin, 2))
add('movingMax-2', 'movingMax(metric.a,2)', call_with_preview('metric.a', f.movingMax, 2))
add('movingMedian-2', 'movingMedian(metric.a,2)', call_with_preview('metric.a', f.movingMedian, 2))
add('movingMedian-3-gaps', 'movingMedian(metric.b,3)', call_with_preview('metric.b', f.movingMedian, 3))
add('movingSum-3', 'movingSum(metric.a,3)', call_with_preview('metric.a', f.movingSum, 3))
add('movingMin-3', 'movingMin(metric.a,3)', call_with_preview('metric.a', f.movingMin, 3))
add('movingMax-3', 'movingMax(metric.a,3)', call_with_preview('metric.a', f.movingMax, 3))
add('movingSum-2-gaps', 'movingSum(metric.b,2)', call_with_preview('metric.b', f.movingSum, 2))
add('movingMin-2-gaps', 'movingMin(metric.b,2)', call_with_preview('metric.b', f.movingMin, 2))
add('movingMax-2-gaps', 'movingMax(metric.b,2)', call_with_preview('metric.b', f.movingMax, 2))
add('movingSum-120s', 'movingSum(metric.a,"2min")', call_with_preview('metric.a', f.movingSum, '2min'))
add('movingSum-2-xff1', 'movingSum(metric.b,2,1)', call_with_preview('metric.b', f.movingSum, 2, xff=1))
add('movingMin-2-xff1', 'movingMin(metric.b,2,1)', call_with_preview('metric.b', f.movingMin, 2, xff=1))
add('movingMax-2-xff1', 'movingMax(metric.b,2,1)', call_with_preview('metric.b', f.movingMax, 2, xff=1))
add('movingMedian-2-xff1', 'movingMedian(metric.b,2,1)', call_with_preview('metric.b', f.movingMedian, 2, xff=1))

# --- Combine ---
add('multiplySeries', 'multiplySeries(metric.a,metric.b)',
    f.multiplySeries(ctx(), oracle_series('metric.a'), oracle_series('metric.b')))
add('multiplySeries-single', 'multiplySeries(metric.a)', f.multiplySeries(ctx(), oracle_series('metric.a')))
add('stddevSeries', 'stddevSeries(metric.a,metric.b)',
    f.stddevSeries(ctx(), oracle_series('metric.a'), oracle_series('metric.b')))
add('rangeOfSeries', 'rangeOfSeries(metric.a,metric.b)',
    f.rangeOfSeries(ctx(), oracle_series('metric.a'), oracle_series('metric.b')))
add('countSeries-wildcard', 'countSeries(host*.cpu.user)', f.countSeries(ctx(), oracle_series('host*.cpu.user')))
add('percentileOfSeries-50', 'percentileOfSeries(host*.cpu.user,50)',
    f.percentileOfSeries(ctx(), oracle_series('host*.cpu.user'), 50))
add('percentileOfSeries-interp', 'percentileOfSeries(host*.cpu.user,50,true)',
    f.percentileOfSeries(ctx(), oracle_series('host*.cpu.user'), 50, True))
add('powSeries', 'powSeries(metric.a,metric.b)',
    f.powSeries(ctx(), oracle_series('metric.a'), oracle_series('metric.b')))
add('asPercent-series-total', 'asPercent(metric.a,metric.b)',
    f.asPercent(ctx(), oracle_series('metric.a'), oracle_series('metric.b')))
add('asPercent-sum-total', 'asPercent(host*.cpu.user)',
    f.asPercent(ctx(), oracle_series('host*.cpu.user')))
add('asPercent-scalar-total', 'asPercent(metric.a,1500)',
    f.asPercent(ctx(), oracle_series('metric.a'), 1500))
add('pct-alias', 'pct(metric.a,metric.b)',
    f.asPercent(ctx(), oracle_series('metric.a'), oracle_series('metric.b')))
add('asPercent-matched-totals', 'asPercent(host{1,2}.cpu.user,host{2,3}.cpu.user)',
    f.asPercent(ctx(), oracle_series('host{1,2}.cpu.user'), oracle_series('host{2,3}.cpu.user')))
add('divideSeriesLists', 'divideSeriesLists(host{1,2}.cpu.user,host{2,3}.cpu.user)',
    f.divideSeriesLists(ctx(), oracle_series('host{1,2}.cpu.user'), oracle_series('host{2,3}.cpu.user')))
add('aggregate-sum', 'aggregate(host*.cpu.user,"sum")',
    f.aggregate(ctx(), oracle_series('host*.cpu.user'), 'sum'))
add('aggregate-avg', 'aggregate(host*.cpu.user,"avg")',
    f.aggregate(ctx(), oracle_series('host*.cpu.user'), 'avg'))
add('aggregateWithWildcards', 'aggregateWithWildcards(cluster.*.cpu.*,"sum",2)',
    f.aggregateWithWildcards(ctx(), oracle_series('cluster.*.cpu.*'), 'sum', 2))
add('sumSeriesWithWildcards', 'sumSeriesWithWildcards(cluster.*.cpu.*,2)',
    f.sumSeriesWithWildcards(ctx(), oracle_series('cluster.*.cpu.*'), 2))
add('averageSeriesWithWildcards', 'averageSeriesWithWildcards(cluster.*.cpu.*,2)',
    f.averageSeriesWithWildcards(ctx(), oracle_series('cluster.*.cpu.*'), 2))
add('multiplySeriesWithWildcards', 'multiplySeriesWithWildcards(cluster.*.cpu.*,2)',
    f.multiplySeriesWithWildcards(ctx(), oracle_series('cluster.*.cpu.*'), 2))

# --- Filters ---
def wild(): return oracle_series('host*.cpu.user')
add('maximumAbove', 'maximumAbove(host*.cpu.user,25)', f.maximumAbove(ctx(), wild(), 25))
add('minimumAbove', 'minimumAbove(host*.cpu.user,15)', f.minimumAbove(ctx(), wild(), 15))
add('maximumBelow', 'maximumBelow(host*.cpu.user,15)', f.maximumBelow(ctx(), wild(), 15))
add('minimumBelow', 'minimumBelow(host*.cpu.user,5)', f.minimumBelow(ctx(), wild(), 5))
add('currentAbove', 'currentAbove(host*.cpu.user,15)', f.currentAbove(ctx(), wild(), 15))
add('currentBelow', 'currentBelow(host*.cpu.user,15)', f.currentBelow(ctx(), wild(), 15))
add('averageAbove', 'averageAbove(host*.cpu.user,10)', f.averageAbove(ctx(), wild(), 10))
add('averageBelow', 'averageBelow(host*.cpu.user,10)', f.averageBelow(ctx(), wild(), 10))
add('filterSeries', 'filterSeries(host*.cpu.user,"max",">=",20)', f.filterSeries(ctx(), wild(), 'max', '>=', 20))
add('highestCurrent', 'highestCurrent(host*.cpu.user,2)', f.highestCurrent(ctx(), wild(), 2))
add('highestMax', 'highestMax(host*.cpu.user,2)', f.highestMax(ctx(), wild(), 2))
add('highestAverage', 'highestAverage(host*.cpu.user,1)', f.highestAverage(ctx(), wild(), 1))
add('lowestCurrent', 'lowestCurrent(host*.cpu.user,2)', f.lowestCurrent(ctx(), wild(), 2))
add('lowestAverage', 'lowestAverage(host*.cpu.user,1)', f.lowestAverage(ctx(), wild(), 1))
add('highest', 'highest(host*.cpu.user,2,"max")', f.highest(ctx(), wild(), 2, 'max'))
add('lowest', 'lowest(host*.cpu.user,2,"sum")', f.lowest(ctx(), wild(), 2, 'sum'))
add('sortByName', 'sortByName(host*.cpu.user)', f.sortByName(ctx(), wild()))
add('sortByName-natural', 'sortByName(server*.cpu,true)', f.sortByName(ctx(), oracle_series('server*.cpu'), True))
add('sortByTotal', 'sortByTotal(host*.cpu.user)', f.sortByTotal(ctx(), wild()))
add('sortByMaxima', 'sortByMaxima(host*.cpu.user)', f.sortByMaxima(ctx(), wild()))
add('sortByMinima', 'sortByMinima(host*.cpu.user)', f.sortByMinima(ctx(), wild()))
add('sortBy', 'sortBy(host*.cpu.user,"sum",false)', f.sortBy(ctx(), wild(), 'sum', False))
add('mostDeviant', 'mostDeviant(host*.cpu.user,2)', f.mostDeviant(ctx(), wild(), 2))
add('exclude', 'exclude(host*.cpu.user,"host[12]")', f.exclude(ctx(), wild(), 'host[12]'))
add('grep', 'grep(host*.cpu.user,"host[12]")', f.grep(ctx(), wild(), 'host[12]'))
add('limit', 'limit(host*.cpu.user,2)', f.limit(ctx(), wild(), 2))
add('removeEmptySeries', 'removeEmptySeries(metric.b)', f.removeEmptySeries(ctx(), one('metric.b')))
add('removeEmptySeries-xff1', 'removeEmptySeries(metric.b,1)', f.removeEmptySeries(ctx(), one('metric.b'), 1))
add('fallbackSeries-missing', 'fallbackSeries(missing.metric,metric.a)',
    f.fallbackSeries(ctx(), oracle_series('missing.metric'), one('metric.a')))
add('fallbackSeries-present', 'fallbackSeries(metric.a,metric.b)',
    f.fallbackSeries(ctx(), one('metric.a'), one('metric.b')))
add('nPercentile', 'nPercentile(metric.a,50)', f.nPercentile(ctx(), one('metric.a'), 50))
add('removeAboveValue', 'removeAboveValue(metric.b,35)', f.removeAboveValue(ctx(), one('metric.b'), 35))
add('removeBelowValue', 'removeBelowValue(metric.a,4)', f.removeBelowValue(ctx(), one('metric.a'), 4))
add('removeAbovePercentile', 'removeAbovePercentile(metric.a,50)',
    f.removeAbovePercentile(ctx(), one('metric.a'), 50))
add('removeBelowPercentile', 'removeBelowPercentile(metric.a,50)',
    f.removeBelowPercentile(ctx(), one('metric.a'), 50))

# --- Grouping ---
add('group', 'group(host1.cpu.user,host2.cpu.user)',
    f.group(ctx(), one('host1.cpu.user'), one('host2.cpu.user')))
add('groupByNode-sum', 'groupByNode(servers.*.*.*,1,"sum")',
    f.groupByNode(ctx(), oracle_series('servers.*.*.*'), 1, 'sum'))
add('groupByNodes-sum', 'groupByNodes(servers.*.*.*,"sum",1,2)',
    f.groupByNodes(ctx(), oracle_series('servers.*.*.*'), 'sum', 1, 2))

# --- maxDataPoints / consolidation pipeline ---
add_mdp('mdp-average', [('metric.a', lambda: one('metric.a'))], 3)
add_mdp('mdp-one', [('metric.a', lambda: one('metric.a'))], 1)
add_mdp('mdp-two', [('metric.a', lambda: one('metric.a'))], 2)
add_mdp('mdp-consolidate-sum', [('consolidateBy(metric.a,"sum")', lambda: f.consolidateBy(ctx(), one('metric.a'), 'sum'))], 3)
add_mdp('mdp-consolidate-max', [('consolidateBy(metric.a,"max")', lambda: f.consolidateBy(ctx(), one('metric.a'), 'max'))], 3)
add_mdp('mdp-consolidate-min', [('consolidateBy(metric.a,"min")', lambda: f.consolidateBy(ctx(), one('metric.a'), 'min'))], 3)
add_mdp('mdp-consolidate-first', [('consolidateBy(metric.a,"first")', lambda: f.consolidateBy(ctx(), one('metric.a'), 'first'))], 3)
add_mdp('mdp-consolidate-last', [('consolidateBy(metric.a,"last")', lambda: f.consolidateBy(ctx(), one('metric.a'), 'last'))], 3)
add_mdp('mdp-consolidate-avgzero', [('consolidateBy(metric.b,"avg_zero")', lambda: f.consolidateBy(ctx(), one('metric.b'), 'avg_zero'))], 3)
add_mdp('mdp-cumulative', [('cumulative(metric.a)', lambda: f.cumulative(ctx(), one('metric.a')))], 3)
add_mdp('mdp-pipeline-derivative', [('derivative(consolidateBy(metric.a,"sum"))',
    lambda: f.derivative(ctx(), f.consolidateBy(ctx(), one('metric.a'), 'sum')))], 3)
add_mdp('mdp-pipeline-aggregate-reset', [('sumSeries(consolidateBy(metric.a,"sum"),metric.b)',
    lambda: f.sumSeries(ctx(), f.consolidateBy(ctx(), one('metric.a'), 'sum'), one('metric.b')))], 3)
add_mdp('mdp-align-240', [('metric.a', lambda: one('metric.a'))], 2)
add_mdp('mdp-delay', [('delay(metric.a,2)', lambda: f.delay(ctx(), one('metric.a'), 2))], 3)
add_mdp('mdp-multi-target', [
    ('metric.a', lambda: one('metric.a')),
    ('scale(metric.b,2)', lambda: f.scale(ctx(), one('metric.b'), 2)),
], 4)

fixture = {
    'version': 1,
    'oracle': {
        'name': 'graphite-web',
        'version': '1.1.10',
        'commit': '6d5d845303eba9d1a2feeec58176420543374991',
        'source': 'webapp/graphite/render/functions.py + render/datalib.py + views.py (renderViewJson)',
        'pinned_graphite_api': '1.1.3 (0886b7a)',
    },
    'base': BASE,
    'step': STEP,
    'data_start': DATA_START,
    'window': {'from': FROM, 'until': UNTIL, 'step': STEP},
    'metrics': [{'name': name, 'values': vals} for name, vals in METRICS.items()],
    'cases': CASES,
}
out = args.out
with open(out, 'w') as fh:
    json.dump(fixture, fh, indent=2, sort_keys=False)
    fh.write('\n')
print('wrote', out, 'cases', len(CASES))
