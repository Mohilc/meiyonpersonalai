"""Global pytest fixtures and isolated test database setup."""
import pytest
from pathlib import Path
from app.config import settings
import mcp_servers.linkedin_server as linkedin_server


@pytest.fixture(scope="session", autouse=True)
def isolate_test_environment(tmp_path_factory):
    """
    Redirects SQLite DB & backups to an isolated pytest temp directory so test runs
    never pollute production data/manager.db, and prevents accidental outbound test blasts.
    """
    orig_db = settings.DB_PATH
    orig_backup = settings.BACKUP_DIR
    orig_li_fn = linkedin_server._get_live_li_at_cookie

    temp_root = tmp_path_factory.mktemp("meiyon_test_db")
    settings.DB_PATH = temp_root / "test_manager.db"
    settings.BACKUP_DIR = temp_root / "backups"
    settings.BACKUP_DIR.mkdir(parents=True, exist_ok=True)
    linkedin_server._get_live_li_at_cookie = lambda: ""

    yield

    linkedin_server._get_live_li_at_cookie = orig_li_fn
    settings.DB_PATH = orig_db
    settings.BACKUP_DIR = orig_backup


@pytest.fixture(autouse=True)
def mock_external_smtp_for_tests(monkeypatch):
    """Prevents unit tests from sending live emails to mock/example addresses."""
    import smtplib

    class _DummySMTP:
        def __init__(self, *args, **kwargs):
            pass
        def __enter__(self):
            return self
        def __exit__(self, exc_type, exc, tb):
            return False
        def login(self, user, password):
            return (235, b"2.7.0 Accepted")
        def send_message(self, msg):
            return {}

    monkeypatch.setattr(smtplib, "SMTP_SSL", _DummySMTP)
