"""Replay the Discord workflow offline with the CD event that missed v3.3.2."""

import contextlib
import io
import json
import os
from pathlib import Path
import textwrap
import unittest
from unittest.mock import mock_open, patch


WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/discord-release.yml"
# Run the actual embedded script, with both the event and HTTP responses supplied by the test.
SOURCE = textwrap.dedent(
    WORKFLOW.read_text(encoding="utf-8").split("<<'PY'\n", 1)[1].rsplit("\n          PY", 1)[0]
)
REPO = "kalibsolomon-pixel/Aurora-Launcher"
RUN = dict(
    event="push", conclusion="success", head_branch="v3.3.2",
    run_started_at="2026-12-23T21:00:33Z", updated_at="2026-12-23T21:20:21Z",
)
RELEASE = dict(
    tag_name="v3.3.2", draft=False, prerelease=False, author={"login": "kalibsolomon-pixel"},
    published_at="2026-12-23T21:20:19Z", body="## What's new\n- Fixed instance creation.",
    html_url=f"https://github.com/{REPO}/releases/tag/v3.3.2",
)


def replay(run=RUN, release=RELEASE, event_name="workflow_run"):
    base = f"https://api.github.com/repos/{REPO}"
    responses = {
        base: {"default_branch": "main"},
        base + "/releases/tags/v3.3.2": release,
    }

    def fetch(request, timeout):
        return io.BytesIO(json.dumps(responses[request.full_url]).encode())

    env = dict(
        GITHUB_REPOSITORY=REPO, GITHUB_EVENT_NAME=event_name, GITHUB_EVENT_PATH="fixture",
        GH_TOKEN="fixture", DRY_RUN="1",
    )
    event = json.dumps({
        "workflow_run": {"workflow_run": run},
        "workflow_dispatch": {"inputs": {"tag": "v3.3.2"}},
        "release": {"release": release},
    }[event_name])
    output = io.StringIO()
    with (
        patch.dict(os.environ, env, clear=True),
        patch("builtins.open", mock_open(read_data=event)),
        patch("urllib.request.urlopen", fetch),
        contextlib.redirect_stdout(output),
    ):
        exec(compile(SOURCE, str(WORKFLOW), "exec"), {})
    return output.getvalue()


class DiscordReleaseTest(unittest.TestCase):
    def test_published_draft_and_bot_release_each_send_once(self):
        for author in ("kalibsolomon-pixel", "github-actions[bot]"):
            with self.subTest(author=author):
                output = replay(release=dict(RELEASE, author={"login": author}))
                self.assertEqual(output.count('"embeds"'), 1, output)
                self.assertIn("Announced release v3.3.2.", output)

    def test_rerun_does_not_reannounce_an_existing_release(self):
        self.assertNotIn('"embeds"', replay(run=dict(RUN, run_started_at="2026-12-23T21:20:20Z")))

    def test_failed_cd_does_not_post(self):
        self.assertNotIn('"embeds"', replay(run=dict(RUN, conclusion="failure")))

    def test_unpublished_tag_fails_visibly(self):
        with self.assertRaisesRegex(SystemExit, "not published"):
            replay(release=dict(RELEASE, draft=True, published_at=None))

    def test_manual_and_direct_release_events_still_work(self):
        for event_name in ("workflow_dispatch", "release"):
            with self.subTest(event_name=event_name):
                self.assertEqual(replay(event_name=event_name).count('"embeds"'), 1)


if __name__ == "__main__":
    unittest.main()
