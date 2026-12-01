#!/usr/bin/env python3
"""Reject version expressions accidentally encoded as RPM capability names."""
import subprocess
import sys


def validate_names(names):
    for name in names:
        if not name.startswith('(') and any(char.isspace() or char in '<>=' for char in name):
            raise ValueError(f'RPM dependency expression encoded as a literal capability: {name}')


def main():
    for tag in ('REQUIRENAME', 'RECOMMENDNAME'):
        names = subprocess.check_output(
            ['rpm', '-qp', '--qf', f'[%{{{tag}}}\\n]', sys.argv[1]], text=True,
        ).splitlines()
        validate_names(names)


if __name__ == '__main__':
    main()
