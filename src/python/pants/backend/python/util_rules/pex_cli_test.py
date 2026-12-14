# Copyright 2020 Pants project contributors (see CONTRIBUTORS.md).
# Licensed under the Apache License, Version 2.0 (see LICENSE).

from pathlib import Path

import pytest

from pants.backend.python.util_rules import pex_cli
from pants.backend.python.util_rules.pex_cli import PexCliProcess
from pants.engine.fs import DigestContents
from pants.engine.process import Process
from pants.engine.rules import QueryRule
from pants.testutil.rule_runner import RuleRunner


@pytest.fixture
def rule_runner() -> RuleRunner:
    return RuleRunner(
        rules=[
            *pex_cli.rules(),
            QueryRule(Process, (PexCliProcess,)),
        ]
    )


def test_custom_ca_certs(tmp_path: Path, rule_runner: RuleRunner) -> None:
    certs_file = tmp_path / "certsfile"
    certs_file.write_text("Some fake cert")
    rule_runner.set_options(
        [f"--ca-certs-path={certs_file}"],
        env_inherit={"PATH", "PYENV_ROOT", "HOME"},
    )
    proc = rule_runner.request(
        Process,
        [PexCliProcess(subcommand=(), extra_args=("some", "--args"), description="")],
    )

    cert_index = proc.argv.index("--cert")
    assert proc.argv[cert_index + 1] == "certsfile"

    files = rule_runner.request(DigestContents, [proc.input_digest])
    chrooted_certs_file = [f for f in files if f.path == "certsfile"]
    assert len(chrooted_certs_file) == 1
    assert b"Some fake cert" == chrooted_certs_file[0].content


def test_pass_global_args_to_pex_cli_subsystem(tmp_path: Path, rule_runner: RuleRunner) -> None:
    """Test that arbitrary global arguments can be passed to the pex tool process."""
    rule_runner.set_options(["--pex-cli-global-args='--foo=bar --baz --spam=eggs'"])
    proc = rule_runner.request(
        Process,
        [PexCliProcess(subcommand=(), extra_args=(), description="")],
    )
    assert "--foo=bar --baz --spam=eggs" in proc.argv


def test_search_path_replaces_inherited_path(rule_runner: RuleRunner) -> None:
    def build(search_path: tuple[str, ...] | None, path: str) -> Process:
        rule_runner.set_options([], env={"PATH": path})
        return rule_runner.request(
            Process,
            [PexCliProcess(subcommand=(), extra_args=(), description="", search_path=search_path)],
        )

    inherited = build(None, "/job/bin:/usr/bin")
    assert inherited.argv[inherited.argv.index("--python-path") + 1] == "/job/bin:/usr/bin"
    assert inherited.env["PATH"].startswith("/job/bin:/usr/bin")

    pinned = build(("/py/bin", "/usr/bin"), "/job/bin:/usr/bin")
    assert pinned.argv[pinned.argv.index("--python-path") + 1] == "/py/bin:/usr/bin"
    assert pinned.env["PATH"] == "/py/bin:/usr/bin"
    assert pinned == build(("/py/bin", "/usr/bin"), "/other/bin:/usr/bin")
