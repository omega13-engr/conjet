"""Report cold compatibility lanes that cannot enforce the current deadline."""

import json


CASE_WALL_SECONDS = 15
DEFERRAL_REASON = (
    'The cold launcher does not enforce one deadline across VM setup, '
    'fixture execution and verified engine teardown.'
)


def record_cold_lane_deferral(path, engine, selected):
    """Leave a receipt before any runtime process or temporary VM is started."""
    cases = {
        case['id']: {
            'passed': False,
            'status': 'incomplete',
            'started': False,
            'wall_budget_seconds': CASE_WALL_SECONDS,
        }
        for case in selected
    }
    with path.open('x') as stream:
        json.dump({
            'passed': False,
            'engine': engine,
            'status': 'incomplete',
            'started': False,
            'timed_out': False,
            'cleanup_required': False,
            'wall_budget_seconds': CASE_WALL_SECONDS,
            'reason': DEFERRAL_REASON,
            'cases': cases,
        }, stream, indent=2)
        stream.write('\n')
    return 2
