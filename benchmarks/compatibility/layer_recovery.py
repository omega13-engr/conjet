"""Explicit disposable-volume storage faults, never the production engine."""
import subprocess
import time
from pathlib import Path

from .run import remaining_case_timeout
from .startup_resources import native_memory


def exercise(docker, restart, report, archive, idle_probe=None):
    result = report['layer_storage_recovery'] = {'cases': [], 'cleanup': False}
    docker('recovery-load-test-image', 'load', '--input', str(archive), timeout=13)
    docker('recovery-volume', 'volume', 'create', 'layer-recovery-qa', timeout=13)

    def case(name, memory=None):
        started = time.monotonic()
        row = {'name': name, 'passed': False}
        result['cases'].append(row)
        try:
            limits = ['--memory', memory] if memory else []
            response = docker('recovery-' + name, 'run', '--rm', '--name', 'layer-recovery-qa', *limits,
                              '--user', '0', '--mount', 'type=volume,source=layer-recovery-qa,target=/qa',
                              '--env', 'CONJET_LAYER_RECOVERY_QA=/qa/layer-recovery',
                              'layer-recovery-qa:latest', '--ignored', '--exact',
                              'layer_store::recovery_tests::' + name, '--nocapture', timeout=13)
            if '1 passed; 0 failed' not in response.stdout:
                raise AssertionError('storage fixture did not execute exactly one test')
            row['passed'] = True
        except (subprocess.TimeoutExpired, TimeoutError):
            row['timeout'] = True
            raise
        finally:
            row['elapsed_seconds'] = time.monotonic() - started
            row['timeout'] = row.get('timeout', False) or row['elapsed_seconds'] > 15

    idle_error = None
    try:
        case('real_enospc_rolls_back_and_recovers')
        case('killed_transactions_recover_without_partial_snapshots')
        case('active_canary_survives_measured_cgroup_reclaim', '256m')
        if idle_probe is not None:
            try:
                observe_idle(idle_probe, result)
            except TimeoutError as error:
                # Retain the failed idle gate, but still verify the independent
                # durable canary after reboot before closing this owned fixture.
                idle_error = error
        restart()
        case('published_content_survives_vm_restart')
        result['interruption_boundaries'] = ['receipt complete before blob sync', 'after snapshot sync before rename']
        result['interrupted_inside_sync'] = False
    finally:
        docker('recovery-remove-container', 'rm', '--force', 'layer-recovery-qa', checked=False, timeout=2)
        docker('recovery-remove-volume', 'volume', 'rm', 'layer-recovery-qa', timeout=2)
        result['cleanup'] = True
    if idle_error is not None:
        raise idle_error
    result['passed'] = True


def observe_idle(probe, result):
    started = time.monotonic()
    deadline = started + min(12, remaining_case_timeout(12))
    session, _pid = probe
    if not Path(session).is_relative_to('/Volumes/ExternalSSD/dev_workspace/tmp'):
        raise ValueError('idle probe requires owned scratch')
    row = result['idle_reclaim'] = {'passed': False, 'policy_changed': False}
    try:
        first = native_memory(probe, full=True)
        row['before'] = first
        while True:
            current = native_memory(probe, full=True)
            row['after'] = current
            ledger = current['memory_ledger']
            if not ledger['ok'] or current['balloon']['reclaim_failures']:
                raise AssertionError('idle reclaim ownership accounting failed')
            if current['target_mib'] < current['configured_mib'] and ledger['discarded_hard_zero_bytes'] > 0:
                row['passed'] = True
                break
            if time.monotonic() >= deadline:
                raise TimeoutError('automatic idle hard reclamation was not observed')
            time.sleep(min(0.1, max(0, deadline - time.monotonic())))
    except TimeoutError:
        row['timeout'] = True
        raise
    finally:
        row['elapsed_seconds'] = time.monotonic() - started
        row['timeout'] = row.get('timeout', False) or row['elapsed_seconds'] > 15
