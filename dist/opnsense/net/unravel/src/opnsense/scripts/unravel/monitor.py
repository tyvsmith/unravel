#!/usr/local/bin/python3 -B
# SPDX-License-Identifier: BSD-2-Clause
"""Fixed configd actions. Validate the saved configuration and live shaper before starting unRAVEL."""

from contextlib import contextmanager
import fcntl
import hashlib
from ipaddress import IPv4Network, IPv4Address
import json
import math
import os
from pathlib import Path
import re
import selectors
import signal
import stat
import subprocess
import sys
import syslog
from tempfile import TemporaryDirectory
import time
import tomllib
from xml.etree.ElementTree import ParseError

sys.path.insert(0, '/usr/local/opnsense/service')
from modules import config
from bindings import DIRECTIONS, Rejected, check_rule, require, resolve


CONFIG = Path('/usr/local/etc/unravel.toml')
STAGE = CONFIG.with_name('.unravel.new.toml')
RUN = Path('/var/run/unravel')
STORE = Path('/var/db/unravel')
SESSION = RUN / 'unravel.json'
SNAPSHOT = RUN / 'status.json'
PID = '/var/run/unravel.pid'
LOCK = '/var/run/unravel.lock'
CAKE_LOCK = Path('/var/run/cake-dnctl.lock')
DAEMON = '/usr/local/bin/unravel'
LAW = Path('/usr/local/share/unravel/cake.lua')
RC = ['/usr/sbin/service', 'unravel']
WAN_LOSS = {'route_changed', 'route_missing', 'route_mismatch', 'route_rejected', 'route_ambiguous'}
TRANSIENT = {'busy', 'timeout', 'inspection_failed', 'status_failed', 'output_limit', 'route_unknown'}
# Allow the rc.d supervisor its full five seconds plus service(8) overhead.
STOP_TIMEOUT = 6
MANAGED = b'# Managed by os-unravel\n'


def command(argv, timeout=0.4, allowed=(0,), error='inspection_failed'):
    """Bound output and wall time, including per-flow listings on a busy firewall."""
    deadline = time.monotonic() + timeout
    output = bytearray()
    with subprocess.Popen(argv, start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as process, selectors.DefaultSelector() as selector:
        try:
            selector.register(process.stdout, selectors.EVENT_READ)
            while selector.select(max(0, deadline - time.monotonic())):
                block = os.read(process.stdout.fileno(), 65536)
                if not block:
                    code = process.wait(timeout=max(0, deadline - time.monotonic()))
                    require(code in allowed, error)
                    return code, output.decode(errors='replace')
                output.extend(block)
                require(len(output) <= 1024 * 1024, 'output_limit')
                require(time.monotonic() < deadline, 'timeout')
            raise Rejected('timeout')
        finally:
            if process.returncode is None:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass


def private_file(path, limit=16384):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, 'rb') as stream:
        meta = os.fstat(fd)
        require(stat.S_ISREG(meta.st_mode) and meta.st_uid == meta.st_gid == 0 and meta.st_nlink == 1
                and stat.S_IMODE(meta.st_mode) == 0o600, 'unsafe_file')
        data = stream.read(limit + 1)
        require(len(data) <= limit, 'oversized_file')
        return data


def unique_fields(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), 'invalid_snapshot')
    return obj


def sample(plan):
    try:
        return project_sample(plan)
    except (KeyError, TypeError, ValueError, OverflowError, RecursionError) as exc:
        raise Rejected('invalid_snapshot') from exc


def project_sample(plan):
    raw = json.loads(private_file(SNAPSHOT).decode(), object_pairs_hook=unique_fields)
    invalid = 'invalid_snapshot'
    mode = plan['mode']
    control = mode == 'control'
    require(type(raw['version']) is int and raw['version'] == 1
            and raw['instance'] == 'unravel' and raw['mode'] == mode, invalid)
    for field in ('seq', 'timestamp_ms', 'sample_age_ms', 'reflectors_total'):
        value = raw[field]
        if value is not None or field in ('seq', 'timestamp_ms'):
            require(type(value) is int and 0 <= value < 2**53, invalid)
    require(raw['reflectors_total'] is None or raw['reflectors_total'] <= 6, invalid)
    session = raw.get('control_session')
    if control:
        require(isinstance(session, str) and re.fullmatch('[0-9a-f]{16}', session), invalid)
    outage = raw.get('delay_outage', False)
    require(type(outage) is bool, invalid)
    elapsed = time.time_ns() // 1_000_000 - raw['timestamp_ms']
    require(elapsed >= 0, invalid)
    # Allowlist public readings. Session markers stay private.
    sample = {k: raw[k] for k in ('version', 'instance', 'mode', 'seq', 'timestamp_ms',
                                  'sample_age_ms', 'reflectors_total')}
    sample.update(reflectors_healthy=None, reason=None, last_error=None)
    for direction in DIRECTIONS:
        entry = raw[direction]
        sample[direction] = None
        if direction not in plan['targets']:
            require(entry is None, invalid)
            continue
        values = {}
        for field in ('commanded_kbps', 'verified_kbps'):
            value = entry[field]
            if control and (field == 'verified_kbps' or value is not None):
                require(type(value) is int and 1 <= value <= 4294967, invalid)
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
    return sample, session, elapsed, outage


def readings(plan, expected):
    data, session, elapsed, outage = sample(plan)
    control = plan['mode'] == 'control'
    require(not control or session == expected, 'invalid_snapshot')
    age = data['sample_age_ms']
    if age is not None:
        age += elapsed
    if age is None or age > 3000:
        return dict(snapshot_state='stale', age_ms=age, health='degraded', reason='stale')
    health, why = ('controlling' if control else 'monitoring'), 'ok'
    if age > 2000:
        health, why = 'degraded', 'heartbeat_gap'
    elif (plan['settings']['law'] in ('sqma', 'sqma_fast') and data['seq'] > 12
          and all(data[d]['excess_delay_ms'] is None for d in plan['targets'])):
        health = 'suspended' if control and outage else 'degraded'
        why = 'delay_unavailable'
    return dict(snapshot_state='fresh', snapshot=data, age_ms=age, health=health, reason=why)


def read_plan():
    try:
        data = config.Config('/conf/config.xml').get()
        settings = data.get('OPNsense', {}).get('Unravel', {'enabled': '0'})
        require(settings.get('enabled') in ('0', '1'), 'invalid_settings')
        return data, resolve(data) if settings['enabled'] == '1' else None
    except (TypeError, ValueError, KeyError, AttributeError, ParseError) as exc:
        raise Rejected('invalid_binding') from exc


def fingerprint(plan):
    return hashlib.sha256(json.dumps(plan, sort_keys=True).encode()).hexdigest()


def check_directory(directory):
    meta = directory.lstat()
    require(stat.S_ISDIR(meta.st_mode) and meta.st_uid == meta.st_gid == 0
            and stat.S_IMODE(meta.st_mode) == 0o700, 'unsafe_directory')


def prepare_directories():
    for directory in (RUN, STORE):
        directory.mkdir(mode=0o700, exist_ok=True)
        check_directory(directory)


def managed_config():
    # Preserve manual edits, including changes made while the controller was stopped.
    if CONFIG.is_symlink() or not CONFIG.exists():
        return None
    content = private_file(CONFIG)
    header, _, body = content.partition(b'\n')
    if header == b'# os-unravel sha256 ' + hashlib.sha256(body).hexdigest().encode() and body.startswith(MANAGED):
        return content
    return None


def inspect_routes(plan):
    # Reject ambiguous longest matches before asking the kernel for each route.
    _, output = command(['/usr/bin/netstat', '--libxo', 'json', '-rn', '-f', 'inet', '-F', '0'],
                        timeout=1, error='route_unknown')
    routes = {}
    try:
        family, = json.loads(output)['statistics']['route-information']['route-table']['rt-family']
        require(family['address-family'] == 'Internet', 'route_unknown')
        for row in family['rt-entry']:
            dest = row['destination']
            network = IPv4Network('0.0.0.0/0' if dest == 'default' else dest)
            routes[network] = None if network in routes else row
        require(routes, 'route_unknown')
        selected = {}
        default = IPv4Network('0.0.0.0/0')
        hosts = (['default'] if default in routes else []) + plan['hosts']
        for host in hosts:
            key = default
            if host != 'default':
                addr = IPv4Address(host)
                key = max((n for n in routes if addr in n), key=lambda n: n.prefixlen, default=None)
            require(key is not None, 'route_missing')
            row = routes[key]
            require(row is not None, 'route_ambiguous')
            require(row['interface-name'] == plan['interface'], 'route_mismatch')
            flags = row['flags']
            require(re.fullmatch('[a-zA-Z123]+', flags), 'route_unknown')
            require('U' in flags and not set('RBb').intersection(flags), 'route_rejected')
            gateway = row['gateway']
            if not re.fullmatch(r'link#\d+', gateway):
                IPv4Address(gateway)
            selected[host] = gateway
    except (KeyError, TypeError, ValueError) as exc:
        raise Rejected('route_unknown') from exc

    for host, gateway in selected.items():
        _, text = command(['/sbin/route', '-n', 'get', '-inet', host, '-fib', '0'], error='route_unknown')
        fields = {}
        for line in text.splitlines():
            key, sep, value = line.partition(':')
            if sep:
                require(key.strip() not in fields, 'route_unknown')
                fields[key.strip()] = value.strip()
        target = fields.get('route to')
        require(target == host or (host == 'default' and target == '0.0.0.0'), 'route_unknown')
        require(fields.get('fib', '0') == '0', 'route_unknown')
        require(fields.get('interface') == plan['interface'] and
                (gateway.startswith('link#') or fields.get('gateway') == gateway), 'route_mismatch')
        flags = fields.get('flags', '')
        require(re.fullmatch('<[A-Z0-9_,]+>', flags), 'route_unknown')
        names = flags[1:-1].split(',')
        require('UP' in names and not {'REJECT', 'BLACKHOLE', 'BROADCAST'}.intersection(names), 'route_rejected')
    return fingerprint(selected)


def inspect_rules(plan):
    rules = command(['/sbin/ipfw', '-a', 'list'])[1].splitlines()
    return {direction: check_rule(target, rules) for direction, target in plan['targets'].items()}


@contextmanager
def cake_lock():
    # The wrapper may proceed without a lock. This only skips witnessed reloads.
    if not CAKE_LOCK.exists():
        yield
        return
    with CAKE_LOCK.open('rb') as lock:
        fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
        yield


def recheck(plan, routes):
    require(inspect_routes(plan) == routes, 'route_changed')
    with cake_lock():
        inspect_rules(plan)


def bindings(pairs, error='inspection_failed'):
    try:
        _, output = command([DAEMON, '--bindings', json.dumps(pairs)], error=error)
        rows = json.loads(output)
        require([[r['pipe'], r['queue']] for r in rows] == pairs, error)
        return rows
    except FileNotFoundError as exc:
        raise Rejected('binding_unavailable') from exc
    except (ValueError, TypeError, KeyError) as exc:
        raise Rejected(error) from exc


def preflight(plan):
    """Explicit actions check topology only. Scheduler parameters have no safe live query."""
    command(['/sbin/kldstat', '-q', '-m', 'dummynet'], error='module_missing')
    targets = plan['targets'].values()
    with cake_lock():
        inspect_rules(plan)
        rows = bindings([[t['pipe'], t['queue']] for t in targets])
        for target, row in zip(targets, rows, strict=True):
            scheduler = row['scheduler']
            require(row['delay_ms'] == int(target['pipe_config'].get('delay') or 0), 'unsupported_pipe')
            if scheduler == 'FQ_CODEL' and (target['expected'] == 'cake' or target['cake']):
                raise Rejected('scheduler_fallback')
            require(scheduler == target['expected'].upper(), 'scheduler_mismatch')
            require(scheduler != 'CAKE' or target['cake'], 'override_mismatch')
            require(row['mask'] == target['queue_config']['mask'], 'mask_mismatch')
            require(str(row['weight']) == target['queue_config']['weight'], 'queue_mismatch')
    if any(target['expected'] == 'cake' for target in targets):
        command(['/sbin/kldstat', '-q', '-m', 'dn_cake'], error='module_missing')


def running():
    code, output = command(RC + ['onestatus'], allowed=(0, 1), error='status_failed')
    if code:
        require(output.strip() == 'unravel is not running.', 'status_failed')
        return None
    _, pid = command(['/bin/pgrep', '-L', '-F', PID, '-U', 'root', '-x', 'unravel'],
                     0.2, error='unowned_service')
    require(pid.strip().isdigit() and output.strip() == f'unravel is running as pid {pid.strip()}.',
            'unowned_service')
    # A new supervisor can reuse the old process number after a crash.
    meta = Path(PID).lstat()
    require(stat.S_ISREG(meta.st_mode) and meta.st_uid == 0 and meta.st_nlink == 1, 'unowned_service')
    return dict(pid=int(pid), pidfile=[meta.st_dev, meta.st_ino, meta.st_ctime_ns])


def require_owner(process, record):
    require(record.get('pid') == process['pid'] and record.get('pidfile') == process['pidfile'],
            'unowned_service')


def read_session():
    if not SESSION.exists():
        return {}
    check_directory(RUN)
    record = json.loads(private_file(SESSION), object_pairs_hook=unique_fields)
    require(isinstance(record, dict) and record, 'unowned_service')
    return record


def save_session(record):
    content = json.dumps(record).encode()
    require(len(content) <= 16384, 'oversized_file')
    with TemporaryDirectory(dir=RUN) as directory:
        pending = Path(directory) / SESSION.name
        pending.write_bytes(content)
        pending.replace(SESSION)


def reason(exc):
    if isinstance(exc, Rejected):
        return str(exc)
    if isinstance(exc, BlockingIOError):
        return 'busy'
    if isinstance(exc, subprocess.TimeoutExpired):
        return 'timeout'
    return 'inspection_failed'


def status(diagnostics=False):
    result = dict(version=1, mode='monitor', enabled=None, service='unknown', health='unknown',
                  reason='backend_unavailable', bindings=dict.fromkeys(DIRECTIONS), snapshot_state='missing',
                  age_ms=None, snapshot=None)
    if diagnostics:
        result['counters'] = {}
    try:
        record = read_session()
        if 'previous' in record and os.path.exists(LOCK):
            # Distinguish a live apply from a marker left after an interruption.
            with open(LOCK, 'rb') as lock:
                fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
                record = read_session()
        if record.get('rates'):
            result['mode'] = 'control'
        process = running()
        result['service'] = 'running' if process else 'stopped'
        if 'previous' in record:
            # Polling never inspects dummynet. Stop verifies the original base rates.
            raise Rejected('recovery_required' if not process and record.get('rates') else 'startup_uncertain')
        if record and not process:
            fallback = 'recovery_required' if record.get('rates') else 'unexpected_exit'
            result.update(health='suspended', reason=record.get('paused', fallback))
            return result
        _, plan = read_plan()
        result['enabled'] = bool(plan)
        if plan is None:
            result.update(health='suspended' if process else 'disabled', reason='pending_apply' if process else 'disabled')
            return result
        if not record:
            result['mode'] = plan['mode']
        if not process:
            result.update(health='stopped', reason='service_stopped')
            return result
        require_owner(process, record)
        require(record['plan'] == fingerprint(plan), 'pending_apply')
        require(record['file'] == hashlib.sha256(private_file(CONFIG)).hexdigest(), 'config_changed')
        for direction, target in plan['targets'].items():
            result['bindings'][direction] = dict(pipe=target['pipe'], queue=target['queue'],
                                                expected=target['expected'], scheduler=None)
        # Only diagnostics and the controller guard inspect the live forwarding path.
        if diagnostics:
            require(record['routes'] == inspect_routes(plan), 'route_changed')
            with cake_lock():
                result['counters'] = inspect_rules(plan)
        try:
            result.update(readings(plan, record.get('control_session')))
        except FileNotFoundError:
            result.update(health='degraded', reason='missing')
        except (Rejected, OSError):
            result.update(health='degraded', reason='invalid', snapshot_state='invalid')
    except (Rejected, OSError, ValueError, TypeError, IndexError, KeyError, subprocess.TimeoutExpired) as exc:
        result.update(health='suspended', reason=reason(exc), snapshot=None)
        if result['reason'] in TRANSIENT:
            result.update(health='unknown', enabled=None)
    return result


def remove_snapshot():
    if SNAPSHOT.is_symlink() or SNAPSHOT.exists():
        private_file(SNAPSHOT)
        SNAPSHOT.unlink()


def stop_verified(process, candidate_digest=None):
    require(running() == process, 'unowned_service')
    if candidate_digest is not None:
        require(hashlib.sha256(private_file(CONFIG)).hexdigest() == candidate_digest, 'config_changed')
    command(RC + ['onestop'], STOP_TIMEOUT, error='stop_failed')
    require(not running(), 'stop_failed')


def require_stopped(error):
    # daemon(8) opens its pidfile before detaching. Also exclude an orphan without a supervisor.
    require(not os.path.lexists(PID), error)
    command(['/bin/pgrep', '-U', 'root', '-x', 'unravel'], allowed=(1,), error=error)


def base_rates(plan):
    if plan['mode'] == 'monitor':
        return []
    return [[target['pipe'], target['queue'], int(plan['settings'][direction + '_base']) * 1000]
            for direction, target in plan['targets'].items()]


def at_static_rates(rates):
    if not rates:
        return True
    require(len(rates) == 2, 'recovery_required')
    with cake_lock():
        rows = bindings([[pipe, queue] for pipe, queue, _ in rates], 'recovery_required')
    require(all(r['scheduler'] == 'CAKE' and r['bps'] > 0 for r in rows), 'recovery_required')
    return [r['bps'] for r in rows] == [bps for _, _, bps in rates]


def require_static_rates(rates):
    require(at_static_rates(rates), 'recovery_required')


def shaper_digest(data):
    # Check both applied files and pending GUI edits.
    saved = data['OPNsense']
    paths = ('/usr/local/etc/dnctl.conf', '/usr/local/etc/ipfw.rules',
             '/etc/rc.conf.d/dnctl', '/etc/rc.conf.d/ipfw')
    files = [hashlib.sha256(Path(path).read_bytes()).hexdigest() for path in paths]
    return fingerprint([saved['TrafficShaper'], saved['Cake'], files])


def recovery_plan(record):
    data, plan = read_plan()
    content = private_file(CONFIG)
    require(plan and fingerprint(plan) == record.get('plan')
            and shaper_digest(data) == record.get('shaper')
            and base_rates(plan) == record['rates']
            and hashlib.sha256(content).hexdigest() == record['file'],
            'recovery_required')
    require_stopped('unowned_service')
    return plan, content


def check_package():
    # Offline pkg add can leave a mismatched daemon installed.
    _, package = command(['/usr/local/sbin/pkg-static', 'which', '-q', DAEMON], 3, error='package_mismatch')
    require(package.strip() == Path(__file__).with_name('daemon.pkg').read_text().strip(), 'package_mismatch')


def restore(record):
    check_package()
    plan, content = recovery_plan(record)
    preflight(plan)
    _, session, elapsed, _ = sample(plan)
    require(plan['mode'] == 'control' and session == record['control_session'] and elapsed <= 90000,
            'recovery_required')
    delays = [int(plan['targets'][d]['pipe_config'].get('delay') or 0) for d in DIRECTIONS]
    request = json.dumps(dict(session=session, delay_ms=delays))
    with TemporaryDirectory(dir=RUN) as directory:
        candidate = Path(directory) / CONFIG.name
        candidate.write_bytes(content)
        recovery_plan(record)
        record["restore_attempted"] = True
        save_session(record)
        command([DAEMON, '--restore', str(candidate), request], 3, error='recovery_required')


def recover(record, restart=False):
    require_stopped('unowned_service')
    try:
        pause = None
        if not at_static_rates(record['rates']):
            require(record.get('control_session') and not record.get('restore_attempted'), 'recovery_required')
            restore(record)
            if restart and record.get('restart_allowed') is True:
                pause = 'unexpected_exit'
                record['restart_allowed'] = False
        elif (restart and 'restart_allowed' in record and record.get('control_session')
              and not record.get('restore_attempted')):
            # The sampler may exit at base before the WAN event arrives.
            try:
                plan, _ = recovery_plan(record)
                require(inspect_routes(plan) == record['routes'], 'route_changed')
            except Rejected as exc:
                failure = reason(exc)
                if failure in TRANSIENT:
                    raise
                if failure in WAN_LOSS:
                    pause = failure
        stop(None, record, pause)
    except Exception as exc:
        if isinstance(exc, BlockingIOError) and restart and not record.get('restore_attempted'):
            return 'busy'
        if not record.get('restore_attempted'):
            syslog.syslog(syslog.LOG_ERR, f"os-unravel static recovery failed ({reason(exc)})")
        raise Rejected('recovery_required') from exc
    if restart and not pause:
        syslog.syslog(syslog.LOG_WARNING, 'os-unravel exited at static rates. Check bindings before manual Start.')
    else:
        syslog.syslog(syslog.LOG_NOTICE, 'os-unravel verified static rates after exit, controller stopped')


def stop(process, record, pause=None):
    if process:
        require_owner(process, record)
        stop_verified(process)
    elif record or (os.path.lexists(SNAPSHOT) and managed_config()):
        require_stopped('unowned_service')
    else:
        return
    # A paused session released its pipes after verifying static rates.
    if record and not record.get('paused'):
        require_static_rates(record['rates'])
    check_directory(RUN)
    remove_snapshot()
    if pause:
        for key in ('pid', 'pidfile', 'control_session'):
            record.pop(key, None)
        save_session(dict(record, paused=pause))
    elif record:
        SESSION.unlink()


def rollback_start(record):
    if 'pid' in record and (process := running()):
        require_owner(process, record)
        stop_verified(process, record['file'])
    require_stopped('startup_uncertain')
    require_static_rates(record['rates'])
    previous = record['previous'].encode() if record['previous'] else None
    current = private_file(CONFIG) if os.path.lexists(CONFIG) else None
    remove_snapshot()
    # A stopped service no longer needs the marker, even when an operator replaced the file.
    if current and current != previous and hashlib.sha256(current).hexdigest() == record['file']:
        if previous:
            with TemporaryDirectory(dir=CONFIG.parent) as directory:
                saved = Path(directory) / CONFIG.name
                saved.write_bytes(previous)
                saved.replace(CONFIG)
        else:
            CONFIG.unlink()
    SESSION.unlink()


def render(data, plan, directory):
    from modules import template

    engine = template.Template(target_root_directory=directory)
    engine.set_config(data)
    candidate = Path(directory + str(STAGE))
    require(engine.generate('OPNsense/Unravel') == [str(candidate)], 'render_failed')
    content = private_file(candidate)
    toml = tomllib.loads(content.decode())
    control = plan['mode'] == 'control'
    require(content.startswith(MANAGED) and toml['dry_run'] is (not control)
            and toml['network']['dummynet_control'] is control, 'unsafe_config')
    settings = plan['settings']
    if settings['law'] == 'cake':
        require(toml['law'] == {'name': 'script', 'script': {'path': str(LAW)}}, 'unsafe_config')
        try:
            meta = LAW.lstat()
        except FileNotFoundError as exc:
            raise Rejected('law_unavailable') from exc
        require(stat.S_ISREG(meta.st_mode) and meta.st_uid == 0 and not meta.st_mode & 0o022, 'law_unavailable')
    else:
        require(toml['law']['name'] == 'sqma', 'unsafe_config')
    require(toml['output']['status_file'] and toml['output']['folder'] == str(STORE), 'unsafe_config')
    network = {'dummynet_control': control, 'measurement_fib': 0}
    for direction in DIRECTIONS:
        target = plan['targets'].get(direction)
        network[direction + '_interface'] = plan['interface'] if target else 'none'
        if target:
            network[direction + '_pipe'] = target['pipe']
            if control:
                network[direction + '_queue'] = target['queue']
            for field, suffix in (('_base', '_kbits'), ('_min', '_percent'), ('_max', '_percent')):
                network[direction + field + suffix] = int(settings[direction + field])
    protocol = settings['protocol']
    port = ':2112' if protocol == 'irtt' else ''
    entries = [dict(endpoint=host + port, protocol=protocol) for host in plan['hosts']]
    require(toml['network'] == network and toml['reflectors'] == dict(num_reflectors=len(entries), entries=entries),
            'render_mismatch')
    content = b'# os-unravel sha256 ' + hashlib.sha256(content).hexdigest().encode() + b'\n' + content
    candidate.write_bytes(content)
    command([DAEMON, '--instance', 'unravel', '--config', str(candidate), '--check-config'],
            3, error='control_config_rejected' if control else 'invalid_config')
    return candidate, hashlib.sha256(content).hexdigest()


def wait_for_publisher(plan, since):
    # daemon(8) detaches before unRAVEL completes discovery and its two-second hold.
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        try:
            data, session, _, _ = sample(plan)
            if since <= data['timestamp_ms']:
                return session
        except FileNotFoundError:
            pass
        time.sleep(0.1)
    raise Rejected('startup_timeout')


def start(candidate, plan, digest, routes, restart_allowed):
    require(not os.path.lexists(SESSION), 'session_conflict')
    require_stopped('unowned_service')
    remove_snapshot()
    previous = managed_config()
    require(previous or not os.path.lexists(CONFIG), 'config_changed')
    # Save rollback data before dispatch. Only a confirmed process can authorize a stop.
    pending = dict(file=digest, rates=base_rates(plan), previous=previous.decode() if previous else None)
    save_session(pending)
    process = None
    try:
        candidate.replace(CONFIG)
        since = time.time_ns() // 1_000_000
        command(RC + ['onestart'], 4, error='start_failed')
        deadline = time.monotonic() + 1
        while time.monotonic() < deadline:
            time.sleep(0.1)
            process = running()
            if process:
                break
        require(process, 'startup_failed')
        pending.update(process)
        save_session(pending)
        session = wait_for_publisher(plan, since)
        recheck(plan, routes)
        data, current = read_plan()
        require(running() == process and plan == current, 'startup_changed')
        require(hashlib.sha256(private_file(CONFIG)).hexdigest() == digest, 'config_changed')
        save_session(dict(process, plan=fingerprint(plan), routes=routes, file=digest, rates=pending['rates'],
                          control_session=session, restart_allowed=restart_allowed,
                          shaper=shaper_digest(data) if pending['rates'] else None))
    except Exception as exc:
        # An interrupted service command can leave a descendant still starting.
        if not process and reason(exc) == 'timeout':
            raise Rejected('startup_uncertain') from exc
        try:
            rollback_start(pending)
        except Exception as cleanup:
            if reason(cleanup) == 'recovery_required':
                raise
            raise Rejected('startup_uncertain') from cleanup
        raise


def guard(record, retry):
    if not record.get('rates'):
        return 'checked'
    if record.get('paused'):
        try:
            plan, _ = recovery_plan(record)
            require_static_rates(record['rates'])
            require(inspect_routes(plan) == record['routes'], 'route_changed')
        except Exception as exc:
            failure = reason(exc)
            if failure in WAN_LOSS | TRANSIENT:
                return failure
            # Cancel resume on an operator edit or loss of ownership.
            stop(None, record)
            raise
        return None  # Repeat the full normal startup checks.
    process = running()
    if not process:
        return recover(record, restart=True) or 'recovered'
    state = status(diagnostics=True)
    failure = state['reason']
    lost = state['health'] == 'degraded' and state['snapshot'] is None
    if lost or state['health'] == 'unknown':
        if not retry:
            return 'inspection_failed'
    elif state['health'] != 'suspended' or state['service'] != 'running':
        return 'checked'
    pause = not lost and 'restart_allowed' in record and failure in WAN_LOSS | TRANSIENT
    syslog.syslog(syslog.LOG_WARNING, f"os-unravel stopping controller ({failure})")
    stop(process, record, failure if pause else None)
    return 'inspection_failed' if state['health'] == 'unknown' or failure in ('missing', 'stale', 'invalid') else failure


def operate(action, retry=False):
    record = read_session()
    if 'previous' in record:
        require(action in ('stop', 'remove', 'guard'), 'startup_uncertain')
        rollback_start(record)
        if action == 'guard':
            return 'recovered'
        if action == 'stop':
            return 'stopped'
        record = {}
    # Cancel queued starts even if Stop subsequently needs operator recovery.
    if action in ('stop', 'remove', 'boot') and record.get('paused'):
        stop(None, record)
        record = {}
    if action in ('stop', 'remove') and record.get('rates'):
        record.pop('restart_allowed', None)
        save_session(record)
    if action == 'remove':
        if record.get('rates') and not running():
            recover(record)
            if not any(RUN.iterdir()):
                RUN.rmdir()
            record = {}
        if record or managed_config():
            stop(running(), record)
            if record and not any(RUN.iterdir()):
                RUN.rmdir()
        if managed_config():
            require_stopped('unowned_service')
            CONFIG.unlink()
        if STAGE.exists() and private_file(STAGE).startswith(MANAGED):
            STAGE.unlink()
        return 'removed'
    if action == 'stop':
        stop(running(), record)
        return 'stopped'
    if action == 'guard':
        result = guard(record, retry)
        if result:
            return result

    data, plan = read_plan()
    if action == 'boot':
        if not plan or plan['mode'] != 'monitor' or plan['settings'].get('boot') != '1':
            return 'skipped'
        require(not record.get('rates'), 'session_conflict')
        action = 'start'
    process = running()
    if plan is None:
        require(action == 'reconfigure', 'disabled')
        stop(process, record)
        return 'disabled'
    if action == 'start':
        require(not process, 'already_running')
    require(not os.path.lexists(CONFIG) or managed_config(), 'unmanaged_config')
    check_package()
    # A separate root prevents configctl template reload from replacing the checked file.
    with TemporaryDirectory(dir=CONFIG.parent) as directory:
        candidate, digest = render(data, plan, directory)
        routes = inspect_routes(plan)
        preflight(plan)
        if not process:
            rates = base_rates(plan)
            if record and not record.get('paused') and record['rates'] != rates:
                require_static_rates(record['rates'])
            require_static_rates(rates)
        if action == 'validate':
            return 'valid'
        if action == 'guard':
            require(not process and routes == record['routes'] and digest == record['file'], 'startup_changed')
            recovery_plan(record)
        prepare_directories()
        stop(process, record)
        require(plan == read_plan()[1], 'pending_apply')
        if process:
            recheck(plan, routes)
            require_static_rates(base_rates(plan))
        try:
            start(candidate, plan, digest, routes, restart_allowed=action != 'guard' or record['restart_allowed'])
        except Exception as exc:
            if action == 'guard' and reason(exc) in WAN_LOSS | TRANSIENT and not os.path.lexists(SESSION):
                require_stopped('unowned_service')
                require_static_rates(record['rates'])
                save_session(record)
            raise
    return 'started'


def main(action):
    os.umask(0o077)
    if action in ('status', 'diagnostics'):
        return status(action == 'diagnostics')
    require(action in ('boot', 'validate', 'reconfigure', 'start', 'stop', 'guard', 'remove'), 'invalid_action')
    retries = {"remove": 35, "guard": 1, "stop": 8}.get(action, 0)
    for attempt in range(retries + 1):
        with open(LOCK, 'a') as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                if attempt == retries:
                    raise
            else:
                result = operate(action, attempt > 0)
                if action != 'guard' or result not in TRANSIENT:
                    return {'status': 'ok', 'reason': result}
                if attempt:
                    raise Rejected(result)
        # Release the apply lock before retrying a transient inspection.
        time.sleep(1)


if __name__ == '__main__':
    try:
        require(len(sys.argv) == 2, 'invalid_action')
        reply = main(sys.argv[1])
    except Exception as exc:
        reply = {'status': 'failed', 'reason': reason(exc)}
    if sys.argv[1:] == ['boot'] and reply['status'] != 'ok':
        syslog.syslog(syslog.LOG_WARNING, f"os-unravel monitor startup failed ({reply['reason']})")
    print(json.dumps(reply, allow_nan=False))
    if sys.argv[1:] == ['remove'] and reply['status'] != 'ok':
        if reply['reason'] == 'recovery_required':
            print('Confirm the controller is stopped, verify pipe ownership and reapply the saved static shaper if necessary.', file=sys.stderr)
        if reply['reason'] in ('startup_uncertain', 'unowned_service', 'config_changed'):
            print('Verify service ownership before using service unravel onestop.', file=sys.stderr)
        sys.exit(1)
