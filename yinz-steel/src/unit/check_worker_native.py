"""Read-only preflight before xtask can regenerate either IPC contract."""
import argparse
from pathlib import Path


def check(directory, include):
    source = Path(directory)
    output = Path(include)
    if source.is_symlink() or not source.is_dir() or output.is_symlink() or not output.is_file():
        raise SystemExit(f"invalid IPC contract paths {source}, {output}")
    generated = output.stat().st_mtime_ns
    schemas = [p for p in source.iterdir() if p.suffix == ".proto"]
    if not schemas:
        raise SystemExit(f"no immediate schemas in {source}")
    for schema in schemas:
        if schema.is_symlink() or not schema.is_file():
            raise SystemExit(f"invalid schema {schema}")
        if schema.stat().st_mtime_ns > generated:
            raise SystemExit(f"{schema} is newer than {output}")
    print(f"{len(schemas)} schemas current against {output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--freshness-only", required=True, action="store_true")
    parser.parse_args()
    check("yinz-ipc/src/client_server_contract",
          "yinz-ipc/assets/prost_ipc/generated_client_server_api.rs")
    check("yinz-ipc/src/nested_session_contract",
          "yinz-host-protocol/assets/prost_nested_session/generated_nested_session_api.rs")
