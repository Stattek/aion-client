"""Shared by the log scripts here: takes the log path(s) off the command line, reads without colors.

Real logs (logs/aion-bots-*.log) have ANSI color codes; the scripts' regexes expect plain text.
"""
import re
import sys

ANSI = re.compile(r'\x1b\[[0-9;]*m')


def take_log():
    """Removes the next argument, a log path, from sys.argv and returns it."""
    if len(sys.argv) < 2:
        sys.exit(f'usage: {sys.argv[0]} <log> ... (see SKILL.md)')
    return sys.argv.pop(1)


def lines(path):
    with open(path, errors='replace') as f:
        for line in f:
            yield ANSI.sub('', line)
