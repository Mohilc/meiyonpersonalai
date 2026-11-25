"""Security validation, SSRF defense, selector sanitization, and prompt-injection guards for Autofill."""
import re
import socket
import logging
import ipaddress
from urllib.parse import urlparse, urljoin
from typing import Optional, Dict, List, Tuple
import httpx

from app.services.communication_service import sanitize_untrusted_content

logger = logging.getLogger(__name__)

MAX_URL_LENGTH = 2048
MAX_HTML_BYTES = 2 * 1024 * 1024  # 2 MB cap prevents memory exhaustion DoS
MAX_REDIRECTS = 3
ALLOWED_SCHEMES = ("http", "https")
ALLOWED_SELECTOR_TAGS = ("input", "textarea", "select")

BLOCKED_HOSTNAMES = {
    "localhost",
    "localhost.localdomain",
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
    "ip6-localhost",
    "ip6-loopback",
}


class UnsafeURLError(ValueError):
    """Raised when a URL fails SSRF, scheme, or hostname safety validation."""
    pass


NAT64_WELL_KNOWN_PREFIX = ipaddress.IPv6Network("64:ff9b::/96")


def _is_unsafe_ip(ip_str: str, allow_localhost: bool = False) -> bool:
    """
    Checks whether an IP address belongs to loopback, private, link-local, or reserved ranges.
    Properly unwraps IPv4-mapped IPv6 (::ffff:x.x.x.x) and NAT64 DNS64 (64:ff9b::/96) addresses
    to inspect the true underlying IPv4 destination.
    """
    try:
        ip_obj = ipaddress.ip_address(ip_str.split("%")[0])
    except ValueError:
        return True

    if isinstance(ip_obj, ipaddress.IPv6Address):
        if ip_obj.ipv4_mapped is not None:
            ip_obj = ip_obj.ipv4_mapped
        elif ip_obj in NAT64_WELL_KNOWN_PREFIX:
            ip_obj = ipaddress.IPv4Address(int(ip_obj) & 0xFFFFFFFF)

    if allow_localhost and ip_obj.is_loopback:
        return False

    return bool(
        ip_obj.is_private
        or ip_obj.is_loopback
        or ip_obj.is_link_local
        or ip_obj.is_multicast
        or ip_obj.is_reserved
        or ip_obj.is_unspecified
    )


def validate_external_url(url: str, allow_localhost: bool = False) -> str:
    """
    Validates that a URL is strictly external HTTP/HTTPS and does not target
    loopback, private LAN, cloud metadata (169.254.169.254), or restricted addresses.
    """
    if not url or not isinstance(url, str):
        raise UnsafeURLError("URL must be a non-empty string.")

    clean_url = url.strip()
    if len(clean_url) > MAX_URL_LENGTH:
        raise UnsafeURLError("URL exceeds maximum allowed length (2048 characters).")

    if any(ch in clean_url for ch in ("\r", "\n", "\x00")):
        raise UnsafeURLError("URL contains illegal control characters.")

    parsed = urlparse(clean_url)
    scheme = (parsed.scheme or "").lower()
    if scheme not in ALLOWED_SCHEMES:
        raise UnsafeURLError(f"Unsupported or unsafe URL scheme '{scheme}'. Only HTTP/HTTPS allowed.")

    if parsed.username or parsed.password:
        raise UnsafeURLError("URLs with embedded credentials are not permitted.")

    hostname = (parsed.hostname or "").lower().strip(".")
    if not hostname:
        raise UnsafeURLError("URL is missing a valid hostname.")

    if not allow_localhost and hostname in BLOCKED_HOSTNAMES:
        raise UnsafeURLError(f"Access to internal hostname '{hostname}' is blocked by SSRF policy.")

    # Direct IP literal check
    try:
        ipaddress.ip_address(hostname)
        if _is_unsafe_ip(hostname, allow_localhost=allow_localhost):
            raise UnsafeURLError(f"Access to private/internal IP '{hostname}' is blocked by SSRF policy.")
        return clean_url
    except ValueError:
        pass  # Hostname is a domain name, proceed to DNS resolution check

    # DNS resolution check (guards against DNS pointing to internal IPs)
    try:
        addr_info = socket.getaddrinfo(hostname, parsed.port or (443 if scheme == "https" else 80), proto=socket.IPPROTO_TCP)
        for family, _, _, _, sockaddr in addr_info:
            resolved_ip = sockaddr[0]
            if _is_unsafe_ip(resolved_ip, allow_localhost=allow_localhost):
                raise UnsafeURLError(
                    f"Hostname '{hostname}' resolves to restricted internal IP '{resolved_ip}'."
                )
    except UnsafeURLError:
        raise
    except socket.gaierror:
        # Unresolvable offline / mocked domain: allow schema fallback without hitting internal network
        logger.debug("DNS resolution skipped for offline/mocked domain '%s'.", hostname)

    return clean_url


def safe_fetch_html(
    url: str,
    headers: Optional[Dict[str, str]] = None,
    timeout: float = 8.0,
    max_bytes: int = MAX_HTML_BYTES,
    allow_localhost: bool = False
) -> Optional[str]:
    """
    Fetches HTML from a validated URL with redirect re-validation (anti-SSRF)
    and response size capping (anti-DoS).
    """
    current_url = validate_external_url(url, allow_localhost=allow_localhost)
    req_headers = headers or {}

    with httpx.Client(timeout=timeout, follow_redirects=False, headers=req_headers) as client:
        for _ in range(MAX_REDIRECTS + 1):
            validate_external_url(current_url, allow_localhost=allow_localhost)
            with client.stream("GET", current_url) as resp:
                if resp.status_code in (301, 302, 303, 307, 308):
                    location = resp.headers.get("location")
                    if not location:
                        return None
                    current_url = urljoin(current_url, location)
                    continue

                if resp.status_code != 200:
                    return None

                content_type = (resp.headers.get("content-type") or "").lower()
                if content_type and "html" not in content_type and "text" not in content_type and "xhtml" not in content_type:
                    logger.debug("Skipping non-HTML content-type '%s' from %s", content_type, current_url)
                    return None

                chunks: List[bytes] = []
                total_read = 0
                for chunk in resp.iter_bytes():
                    total_read += len(chunk)
                    if total_read > max_bytes:
                        chunks.append(chunk[: max(0, max_bytes - (total_read - len(chunk)))])
                        logger.warning("Truncated oversized HTML response (>%d bytes) from %s", max_bytes, current_url)
                        break
                    chunks.append(chunk)

                raw_bytes = b"".join(chunks)
                return raw_bytes.decode("utf-8", errors="replace")

    return None


def _escape_css_attr(val: str) -> str:
    """Escapes attribute values cleanly for CSS [attr="..."] selectors."""
    clean = re.sub(r"[\x00-\x1f\x7f]", "", val or "")[:200]
    return clean.replace("\\", "\\\\").replace('"', '\\"')


def build_safe_css_selector(
    tag_name: str,
    elem_id: Optional[str] = None,
    elem_name: Optional[str] = None,
    placeholder: Optional[str] = None
) -> str:
    """Constructs a valid, injection-safe CSS selector for an HTML form element."""
    safe_tag = tag_name.lower() if tag_name.lower() in ALLOWED_SELECTOR_TAGS else "input"

    if elem_id:
        clean_id = re.sub(r"[\x00-\x1f\x7f]", "", elem_id).strip()[:120]
        # Simple CSS identifier can safely use #id; complex IDs use quoted [id="..."]
        if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_\-]*", clean_id):
            return f"#{clean_id}"
        return f'{safe_tag}[id="{_escape_css_attr(clean_id)}"]'

    if elem_name:
        return f'{safe_tag}[name="{_escape_css_attr(elem_name)}"]'

    if placeholder:
        return f'{safe_tag}[placeholder="{_escape_css_attr(placeholder)}"]'

    return safe_tag


def sanitize_html_text(text: str, max_len: int = 500) -> Tuple[str, List[str]]:
    """Strips control chars, caps length, and neutralizes prompt-injection payloads."""
    if not text:
        return "", []
    cleaned = re.sub(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]", " ", str(text)).strip()
    if len(cleaned) > max_len:
        cleaned = cleaned[:max_len]
    return sanitize_untrusted_content(cleaned)
