import re
import sys

def use_ebpf(path):
    try:
        with open(path) as f:
            text = f.read()
    except OSError:
        return False

    try:
        import tomllib
        return tomllib.loads(text).get("use_ebpf") is True
    except ImportError:
        header = re.split(r'^\s*\[', text, maxsplit=1, flags=re.M)[0]
        m = re.search(r'^\s*use_ebpf\s*=\s*(true|false)\b', header, re.M)
        return bool(m and m.group(1) == "true")

def main():
    path = sys.argv[1] if len(sys.argv) > 1 else "/opt/watchdog/config.toml"
    print("true" if use_ebpf(path) else "false")

main()
