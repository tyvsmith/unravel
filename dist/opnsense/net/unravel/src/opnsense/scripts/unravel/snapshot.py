# SPDX-License-Identifier: BSD-2-Clause
"""Project the daemon's private snapshot onto the status API."""

import json
import math
import os
import stat
import time

from bindings import DIRECTIONS, Rejected, require


def private_file(path, limit=16384):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, 'rb') as stream:
        meta = os.fstat(fd)
        require(stat.S_ISREG(meta.st_mode) and meta.st_uid == meta.st_gid == 0 and meta.st_nlink == 1
                and stat.S_IMODE(meta.st_mode) == 0o600, 'unsafe_file')
        data = stream.read(limit + 1)
        require(len(data) <= limit, 'oversized_file')
        return data


def integer(value):
    return type(value) is int and 0 <= value <= 2**53 - 1


def unique_fields(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), 'invalid_snapshot')
    return obj


def project(raw, directions, mode):
    invalid = 'invalid_snapshot'
    require(type(raw['version']) is int and raw['version'] == 1
            and raw['instance'] == 'unravel' and raw['mode'] == mode, invalid)
    for field in ('seq', 'timestamp_ms', 'sample_age_ms', 'reflectors_healthy', 'reflectors_total'):
        if field in ('seq', 'timestamp_ms') or raw[field] is not None:
            require(integer(raw[field]), invalid)
    healthy, total = raw['reflectors_healthy'], raw['reflectors_total']
    require(total is None or total <= 6, invalid)
    require(healthy is None or (total is not None and healthy <= total), invalid)
    sample = {key: raw[key] for key in ('version', 'instance', 'mode', 'seq', 'timestamp_ms',
                                        'sample_age_ms', 'reflectors_healthy', 'reflectors_total')}
    for key in ('reason', 'last_error'):
        require(raw[key] is None or isinstance(raw[key], str), invalid)
        sample[key] = None if raw[key] is None else 'daemon_report'
    for direction in DIRECTIONS:
        entry = raw[direction]
        sample[direction] = None
        if direction not in directions:
            require(entry is None, invalid)
            continue
        values = {}
        for field in ('commanded_kbps', 'verified_kbps'):
            value = entry[field]
            if mode == 'control' and (field == 'verified_kbps' or value is not None):
                require(integer(value) and 1 <= value <= 4294967, invalid)
            else:
                require(value is None, invalid)
            values[field] = value
        for field in ('observed_kbps', 'proposed_kbps', 'excess_delay_ms'):
            value = entry[field]
            if value is not None:
                require(type(value) in (int, float) and math.isfinite(value)
                        and (field == 'excess_delay_ms' or value >= 0), invalid)
            values[field] = value
        sample[direction] = values
    return sample


def read_snapshot(path, directions, result):
    try:
        sample = project(json.loads(private_file(path).decode('utf-8'), object_pairs_hook=unique_fields),
                         directions, result['mode'])
        elapsed = time.time_ns() // 1_000_000 - sample['timestamp_ms']
        require(elapsed >= 0, 'future_snapshot')
    except FileNotFoundError:
        return
    except (Rejected, KeyError, OSError, TypeError, ValueError, OverflowError, RecursionError):
        result['snapshot_state'] = 'invalid'
        return
    result['snapshot_state'] = 'stale'
    if sample['sample_age_ms'] is not None:
        result['age_ms'] = elapsed + sample['sample_age_ms']
        if result['age_ms'] <= 3000:
            result.update(snapshot_state='fresh', snapshot=sample)
