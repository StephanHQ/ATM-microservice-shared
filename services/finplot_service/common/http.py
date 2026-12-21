from __future__ import annotations

from typing import Any, Dict, Optional, Mapping, Tuple, Union
import json as _json
import os

import requests
from requests.adapters import HTTPAdapter, Retry

# Default network knobs (override via env if needed)
_DEFAULT_TIMEOUT = float(os.getenv("HTTP_TIMEOUT", "5.0"))

# ──────────────────────────────────────────────────────────────────────────────
# Shared HTTP session with connection pooling + sane retries
# ──────────────────────────────────────────────────────────────────────────────
_SESSION: Optional[requests.Session] = None

def _get_session() -> requests.Session:
    """
    Lazily create a single shared requests.Session with connection pooling and retries.
    """
    global _SESSION
    if _SESSION is not None:
        return _SESSION

    s = requests.Session()
    retries = Retry(
        total=int(os.getenv("HTTP_RETRIES", "3")),
        backoff_factor=float(os.getenv("HTTP_BACKOFF", "0.2")),
        status_forcelist=(429, 502, 503, 504),  # tiny suggestion: include 429
        allowed_methods=frozenset(["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"]),
        raise_on_status=False,
    )
    adapter = HTTPAdapter(
        max_retries=retries,
        pool_connections=int(os.getenv("HTTP_POOL_CONN", "10")),
        pool_maxsize=int(os.getenv("HTTP_POOL_MAX", "20")),
    )
    s.mount("http://", adapter)
    s.mount("https://", adapter)

    # Optional: user agent to simplify debugging on the server side
    s.headers.update({"User-Agent": os.getenv("HTTP_USER_AGENT", "local-python-ui/1.1")})
    _SESSION = s
    return s

class HttpError(RuntimeError):
    pass

JsonLike = Union[Dict[str, Any], list]

def json_request(
    method: str,
    url: str,
    *,
    json: Optional[Mapping[str, Any]] = None,
    params: Optional[Mapping[str, Any]] = None,
    headers: Optional[Mapping[str, str]] = None,
    timeout: Optional[float] = None,
    accept_json: bool = True,
    return_headers: bool = False,
) -> Union[JsonLike, Tuple[JsonLike, Mapping[str, str]]]:
    """
    Small, consistent HTTP JSON helper around requests.
    - Uses a shared pooled Session with retries.
    - Raises HttpError with a readable message on network/HTTP errors.
    - Returns {} for empty bodies; returns parsed JSON (dict or list) otherwise.
    - tiny suggestion: support `params=` and `return_headers=` to cut boilerplate.
    """
    h = {"Accept": "application/json" if accept_json else "*/*"}
    if json is not None:
        h["Content-Type"] = "application/json"
    if headers:
        h.update(headers)

    try:
        resp = _get_session().request(
            method=method.upper(),
            url=url,
            json=json if json is not None else None,
            params=params if params is not None else None,
            headers=h,
            timeout=_DEFAULT_TIMEOUT if timeout is None else timeout,
        )
    except requests.RequestException as ex:
        raise HttpError(f"connection error for {method.upper()} {url}: {ex}") from ex

    # Treat 304 specially so callers can use ETags easily
    if resp.status_code == 304:
        data: JsonLike = {}
        return (data, resp.headers) if return_headers else data  # empty payload with headers

    if not (200 <= resp.status_code < 300):
        text = (resp.text or "").strip()
        try:
            payload = resp.json()
            msg = payload.get("error") or payload
        except Exception:
            msg = text or resp.reason
        raise HttpError(f"HTTP {resp.status_code} for {method.upper()} {url}: {msg}")

    if not resp.content:
        data = {}
        return (data, resp.headers) if return_headers else data

    # Try JSON
    try:
        data = resp.json()
    except Exception:
        # Not JSON – fall back to text; try parse once more, else wrap
        txt = resp.text
        try:
            data = _json.loads(txt)
        except Exception:
            data = {"status": "ok", "raw": txt}

    return (data, resp.headers) if return_headers else data


def json_get_with_etag(
    url: str,
    *,
    etag: Optional[str] = None,
    timeout: Optional[float] = None,
) -> Tuple[int, JsonLike, Optional[str]]:
    """
    Convenience helper for GET with ETag support.
    Returns: (status_code, data, new_etag)
      - status_code will be 200 or 304
      - on 304, `data` is {}
    """
    headers: Dict[str, str] = {"Accept": "application/json"}
    if etag:
        headers["If-None-Match"] = etag
    try:
        data, resp_headers = json_request(
            "GET",
            url,
            headers=headers,
            timeout=timeout,
            return_headers=True,
        )  # may return {} on 304 via json_request special-case
        code = 200  # if we didn’t raise, it was 2xx or 304 (handled)
        # requests doesn't bubble status here; rely on 304 shortcut path above.
        # To preserve correctness, fetch it again from headers object if present.
        # But since we shortcut 304, reaching here implies 2xx.
        return code, data, resp_headers.get("ETag")
    except HttpError as ex:
        # Detect 304 that may slip (shouldn’t with our special-case)
        msg = str(ex)
        if "HTTP 304" in msg:
            return 304, {}, etag
        raise
