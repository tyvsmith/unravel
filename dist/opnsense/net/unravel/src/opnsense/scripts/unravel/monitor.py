#!/usr/local/bin/python3 -B
# SPDX-License-Identifier: BSD-2-Clause
"""Fixed configd actions. Validate the saved configuration and live shaper before starting unRAVEL."""

from contextlib import contextmanager
import fcntl
import hashlib
import json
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
from bindings import (DIRECTIONS, Rejected, check_route, check_rule,
                      reflector_routes, require, resolve)
from snapshot import private_file, project, read_snapshot, unique_fields


CONFIG = Path('/usr/local/etc/unravel.toml')
STAGE = CONFIG.with_name('.unravel.new.toml')
RUN = Path('/var/run/unravel')
STORE = Path('/var/db/unravel')
SESSION = RUN / 'unravel.json'
SNAPSHOT = RUN / 'status.json'
PID = '/var/run/unravel.pid'
LOCK = '/var/run/unravel.lock'
CAKE_LOCK = Path('/var/run/cake-dnctl.lock')
BINDING = '/usr/local/bin/unravel'
LAW = Path('/usr/local/share/unravel/cake.lua')
RC = ['/usr/sbin/service', 'unravel']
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
    _, table = command(['/usr/bin/netstat', '-rn', '-f', 'inet', '-F', '0'], error='route_unknown')
    routes = reflector_routes(table, plan)
    for address, gateway in routes.items():
        _, route = command(['/sbin/route', '-n', 'get', '-inet', address, '-fib', '0'], error='route_unknown')
        check_route(route, address, gateway, plan['interface'])
    return fingerprint(routes)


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


def binding(pipe, queue, error='inspection_failed'):
    try:
        _, result = command([BINDING, '--binding', str(pipe), str(queue)], error=error)
    except FileNotFoundError as exc:
        raise Rejected('binding_unavailable') from exc
    fields = result.split()
    require(len(fields) == 4 and fields[3].isdigit(), error)
    return fields


def preflight(plan):
    """Explicit actions check topology only. Scheduler parameters have no safe live query."""
    routes = inspect_routes(plan)
    command(['/sbin/kldstat', '-q', '-m', 'dummynet'], error='module_missing')
    targets = plan['targets'].values()
    with cake_lock():
        inspect_rules(plan)
        for target in targets:
            scheduler, mask, weight, _ = binding(target['pipe'], target['queue'])
            if scheduler == 'FQ_CODEL' and (target['expected'] == 'cake' or target['cake']):
                raise Rejected('scheduler_fallback')
            require(scheduler == target['expected'].upper(), 'scheduler_mismatch')
            require(scheduler != 'CAKE' or target['cake'], 'override_mismatch')
            require(mask == target['queue_config']['mask'], 'mask_mismatch')
            require(weight == target['queue_config']['weight'], 'queue_mismatch')
    if any(target['expected'] == 'cake' for target in targets):
        command(['/sbin/kldstat', '-q', '-m', 'dn_cake'], error='module_missing')
    return routes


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
            result.update(health='suspended', reason='recovery_required' if record.get('rates') else 'unexpected_exit')
            return result
        _, plan = read_plan()
        result['enabled'] = bool(plan)
        if plan is None:
            result.update(health='suspended' if process else 'disabled', reason='pending_apply' if process else 'disabled')
            return result
        if not record:
            result['mode'] = plan['mode']
        healthy = 'controlling' if result['mode'] == 'control' else 'monitoring'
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
        read_snapshot(SNAPSHOT, plan['targets'], result)
        sample = result['snapshot']
        if sample is None:
            result.update(health='degraded', reason=result['snapshot_state'])
        elif result['age_ms'] > 2000:
            result.update(health='degraded', reason='heartbeat_gap')
        elif sample['last_error']:
            result.update(health='degraded', reason='daemon_error')
        elif sample['reflectors_healthy'] is None:
            result.update(health=healthy, reason='quorum_unknown')
        elif sample['reflectors_healthy'] < 3:
            result.update(health='degraded', reason='quorum_lost')
        else:
            result.update(health=healthy, reason='ok')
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


def at_rates(rates):
    # Check the session's original pipes even if the saved settings have changed.
    if not rates:
        return True
    matched = True
    require(len(rates) == 2, 'recovery_required')
    with cake_lock():
        for pipe, queue, expected in rates:
            scheduler, _, _, rate = binding(pipe, queue, error='recovery_required')
            require(scheduler == 'CAKE' and int(rate) > 0, 'recovery_required')
            if int(rate) != expected:
                matched = False
    return matched


def require_static_rates(rates):
    require(at_rates(rates), 'recovery_required')


def shaper_digest(data):
    # Reload uses the rendered files. A pending GUI edit may exist only in config.xml.
    saved = data['OPNsense']
    paths = ('/usr/local/etc/dnctl.conf', '/usr/local/etc/ipfw.rules',
             '/etc/rc.conf.d/dnctl', '/etc/rc.conf.d/ipfw')
    files = [hashlib.sha256(Path(path).read_bytes()).hexdigest() for path in paths]
    return fingerprint([saved['TrafficShaper'], saved['Cake'], files])


def recovery_plan(record):
    data, plan = read_plan()
    require(plan and fingerprint(plan) == record.get('plan')
            and shaper_digest(data) == record.get('shaper')
            and base_rates(plan) == record['rates']
            and hashlib.sha256(private_file(CONFIG)).hexdigest() == record['file'],
            'recovery_required')
    require_stopped('unowned_service')
    return plan


def require_last_rates(record, plan):
    # Cron can take a minute to notice a crash. Never reload over a later edit.
    raw = json.loads(private_file(SNAPSHOT), object_pairs_hook=unique_fields)
    sample = project(raw, plan['targets'], 'control')
    age = time.time_ns() // 1_000_000 - sample['timestamp_ms']
    require(record.get('control_session') and raw.get('control_session') == record['control_session']
            and 0 <= age <= 90000 and sample['last_error'] is None, 'recovery_required')
    rates = [[target['pipe'], target['queue'], sample[direction]['verified_kbps'] * 1000]
             for direction, target in plan['targets'].items()]
    require(at_rates(rates), 'recovery_required')


def recover(record):
    require_stopped('unowned_service')
    attempted = record.get('reload_attempted')
    try:
        if not at_rates(record['rates']):
            require(not attempted, 'recovery_required')
            plan = recovery_plan(record)
            # Reject a monitor-only daemon installed since the crash.
            command(['/usr/local/bin/unravel', '--instance', 'unravel', '--config',
                     str(CONFIG), '--check-config'], 3, error='recovery_required')
            # Never hold the shared CAKE lock across the wrapper's exclusive reload.
            require(preflight(plan) == record['routes'], 'route_changed')
            # Persist before dispatch. A timeout cannot tell us whether configd ran.
            save_session(dict(record, reload_attempted=True))
            require_last_rates(record, recovery_plan(record))
            _, reply = command(['/usr/local/sbin/configctl', 'shaper', 'reload'], 7,
                               error='recovery_required')
            require(reply.strip() == 'OK', 'recovery_required')
            attempted = True
        if attempted:
            require(preflight(recovery_plan(record)) == record['routes'], 'route_changed')
        stop(None, record)
    except Exception as exc:
        if not record.get('reload_attempted'):
            syslog.syslog(syslog.LOG_ERR, f"os-unravel static recovery failed ({reason(exc)})")
        raise Rejected('recovery_required') from exc
    syslog.syslog(syslog.LOG_NOTICE, 'os-unravel verified static rates after exit, controller stopped')


def stop(process, record):
    if process:
        require_owner(process, record)
        stop_verified(process)
    elif record or (os.path.lexists(SNAPSHOT) and managed_config()):
        require_stopped('unowned_service')
    else:
        return
    if record:
        require_static_rates(record['rates'])
    check_directory(RUN)
    remove_snapshot()
    if record:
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
    law = {'name': 'sqma'}
    settings = plan['settings']
    if settings['law'] == 'cake':
        try:
            meta = LAW.lstat()
        except FileNotFoundError as exc:
            raise Rejected('law_unavailable') from exc
        require(stat.S_ISREG(meta.st_mode) and meta.st_uid == 0 and not meta.st_mode & 0o022, 'law_unavailable')
        law = {'name': 'script', 'script': {'path': str(LAW)}}
    output = {'folder': str(STORE), 'status_file': True, 'suppress_statistics': True}
    require(toml['law'] == law and toml['output'] == output, 'unsafe_config')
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
    command(['/usr/local/bin/unravel', '--instance', 'unravel', '--config', str(candidate), '--check-config'],
            3, error='control_config_rejected' if control else 'invalid_config')
    return candidate, hashlib.sha256(content).hexdigest()


def wait_for_publisher(plan, since):
    # daemon(8) detaches before unRAVEL completes discovery and its two-second hold.
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        try:
            raw = json.loads(private_file(SNAPSHOT).decode('utf-8'), object_pairs_hook=unique_fields)
            sample = project(raw, plan['targets'], plan['mode'])
            if since <= sample['timestamp_ms'] <= time.time_ns() // 1_000_000:
                if plan['mode'] == 'control':
                    session = raw.get('control_session')
                    require(isinstance(session, str) and re.fullmatch('[0-9a-f]{16}', session), 'invalid_snapshot')
                    return session
                return None
        except FileNotFoundError:
            pass
        time.sleep(0.1)
    raise Rejected('startup_timeout')


def start(candidate, plan, digest, routes):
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
                          control_session=session, shaper=shaper_digest(data) if pending['rates'] else None))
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


def operate(action):
    record = read_session()
    if 'previous' in record:
        require(action in ('stop', 'remove'), 'startup_uncertain')
        rollback_start(record)
        if action == 'stop':
            return 'stopped'
        record = {}
    if action in ('guard', 'remove') and record.get('rates') and not running():
        recover(record)
        if action == 'guard':
            return 'recovered'
        if not any(RUN.iterdir()):
            RUN.rmdir()
        record = {}
    if action == 'remove':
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
        if record.get('rates'):
            state = status(diagnostics=True)
            if state['health'] == 'unknown':
                return state['reason']
            if state['health'] == 'suspended' and state['service'] == 'running':
                syslog.syslog(syslog.LOG_WARNING, f"os-unravel stopping controller ({state['reason']})")
                stop(running(), record)
                return state['reason']
        return 'checked'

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
    # A separate root prevents configctl template reload from replacing the checked file.
    with TemporaryDirectory(dir=CONFIG.parent) as directory:
        candidate, digest = render(data, plan, directory)
        routes = preflight(plan)
        if not process:
            if record:
                require_static_rates(record['rates'])
            require_static_rates(base_rates(plan))
        if action == 'validate':
            return 'valid'
        prepare_directories()
        stop(process, record)
        require(plan == read_plan()[1], 'pending_apply')
        if process:
            recheck(plan, routes)
            require_static_rates(base_rates(plan))
        start(candidate, plan, digest, routes)
    return 'started'


def main(action):
    os.umask(0o077)
    if action in ('status', 'diagnostics'):
        return status(action == 'diagnostics')
    require(action in ('boot', 'validate', 'reconfigure', 'start', 'stop', 'guard', 'remove'), 'invalid_action')
    retries = {"remove": 35, "guard": 1}.get(action, 0)
    for attempt in range(retries + 1):
        with open(LOCK, 'a') as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                if attempt == retries:
                    raise
            else:
                result = operate(action)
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
