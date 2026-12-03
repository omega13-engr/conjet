"""Explicit disposable-volume storage faults, never the production engine."""
import subprocess
import time
from pathlib import Path

from .run import remaining_case_timeout
from .startup_resources import native_memory, process_usage


def exercise_syscalls(docker, report, archive, *, running_sync=False, restart=None):
    row = report['syscall_faults'] = {'passed': False, 'cleanup': False,
                                     'interrupted_inside_sync': None if running_sync else False,
                                     'physical_power_loss': False,
                                     'running_sync_case': running_sync}
    started = time.monotonic()
    volume_created = False
    try:
        docker('syscall-load', 'load', '--input', str(archive), timeout=13)
        docker('syscall-volume', 'volume', 'create', 'layer-syscall-qa', timeout=3)
        volume_created = True
        name = ('running_sync_interruption_recovers' if running_sync
                else 'syscall_eio_and_post_rename_death_recover')
        response = docker('syscall-faults', 'run', '--rm', '--name', 'layer-syscall-qa',
                          '--user', '0', '--mount', 'type=volume,source=layer-syscall-qa,target=/qa',
                          '--env', 'CONJET_LAYER_RECOVERY_QA=/qa/layer-recovery',
                          'layer-recovery-qa:latest', '--ignored', '--exact',
                          'layer_store::recovery_tests::' + name,
                          '--nocapture', timeout=13)
        if '1 passed; 0 failed' not in response.stdout:
            raise AssertionError('syscall fixture did not execute exactly one test')
        if running_sync:
            if 'running_sync_observed=true syscall=syncfs' not in response.stdout:
                raise AssertionError('missing observation inside the kernel sync implementation')
            row['observed_sync_then_killed_before_traced_exit'] = True
            row['kernel_sync_completion_before_signal_delivery'] = 'unknown'
        if restart is not None:
            restart()
            stages = 'in-sync' if running_sync else 'sync-eio,post-rename'
            response = docker('syscall-reboot-content', 'run', '--rm', '--name', 'layer-syscall-qa',
                              '--user', '0', '--mount', 'type=volume,source=layer-syscall-qa,target=/qa',
                              '--env', 'CONJET_LAYER_RECOVERY_QA=/qa/layer-recovery',
                              '--env', 'CONJET_SYSCALL_RESTART_STAGES=' + stages,
                              'layer-recovery-qa:latest', '--ignored', '--exact',
                              'layer_store::recovery_tests::syscall_recovery_content_survives_vm_restart',
                              '--nocapture', timeout=13)
            if '1 passed; 0 failed' not in response.stdout:
                raise AssertionError('reboot content fixture did not execute exactly one test')
            row['reboot_content_verified'] = True
        row['passed'] = True
    finally:
        docker('syscall-remove-container', 'rm', '--force', 'layer-syscall-qa', checked=False, timeout=2)
        if volume_created:
            docker('syscall-remove-volume', 'volume', 'rm', 'layer-syscall-qa', timeout=2)
        row['cleanup'] = True
        row['elapsed_seconds'] = time.monotonic() - started


def exercise(docker, restart, report, archive, idle_probe=None, *, idle_seconds=12):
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
                observe_idle(idle_probe, result, seconds=idle_seconds)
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


def observe_idle(probe, result, *, seconds=12):
    if not 1 <= seconds <= 120:
        raise ValueError('idle observation must be between 1 and 120 seconds')
    started = time.monotonic()
    deadline = started + min(seconds, remaining_case_timeout(seconds))
    session, pid = probe
    if not Path(session).is_relative_to('/Volumes/ExternalSSD/dev_workspace/tmp'):
        raise ValueError('idle probe requires owned scratch')
    row = result['idle_reclaim'] = {'passed': False, 'policy_changed': False,
                                  'observation_budget_seconds': seconds, 'samples': [],
                                  'criterion': 'reduced target and actual balloon convergence for three samples'}
    converged = 0
    try:
        first = native_memory(probe, full=True)
        row['before'] = first
        while True:
            current = native_memory(probe, full=True)
            row['after'] = current
            row['samples'].append({'elapsed_seconds': time.monotonic() - started,
                                   'metrics': current, 'process': process_usage(pid)})
            ledger = current['memory_ledger']
            if not ledger['ok'] or current['balloon']['reclaim_failures']:
                raise AssertionError('idle reclaim ownership accounting failed')
            if time.monotonic() >= deadline:
                raise TimeoutError('automatic idle hard reclamation was not observed within budget')
            if (current['target_mib'] < current['configured_mib']
                    and current['balloon']['actual_pages'] == current['target_pages']
                    and ledger['discarded_hard_zero_bytes'] > 0):
                converged += 1
            else:
                converged = 0
            row['converged_samples'] = converged
            if converged >= 3:
                row['passed'] = True
                break
            time.sleep(min(1, max(0, deadline - time.monotonic())))
    except TimeoutError:
        row['timeout'] = True
        raise
    finally:
        row['elapsed_seconds'] = time.monotonic() - started
        row['timeout'] = row.get('timeout', False) or row['elapsed_seconds'] > seconds
