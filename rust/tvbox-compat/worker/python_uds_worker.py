"""Bundled TVBox UDS worker. CPython 3.8+, run ONLY as `python -I -S -B`.

No TCP listener, installs, Chaquopy, or in-process interpreter. JSON wire v1 uses
u32 big-endian lengths, max 4 MiB, depth 32 / 65536 nodes. SDK side effects are
host RPCs; missing capabilities and unsupported SDK assumptions raise errors.
This is process isolation, not an OS sandbox for malicious Python code.
"""
import base64
import builtins
import hashlib
import hmac
import importlib.abc
import importlib.util
import inspect
import json
import math
import os
import re
import socket
import struct
import sys
import threading
import types
from urllib.parse import urljoin

MAX_FRAME = 4 * 1024 * 1024
MAX_MODULE = 1024 * 1024
MAX_SOURCE = 2 * 1024 * 1024
MAX_SOURCES = 16
MAX_CONFIG = 8 * 1024 * 1024
RESERVED = {"base", "requests", "lxml", "tvbox_host", "Crypto", "Cryptodome"}


class UnsupportedSdk(RuntimeError):
    pass


class ProtocolError(RuntimeError):
    pass


def _utf8_size(value):
    return len(value.encode("utf-8"))


def _check_json(value):
    nodes = 0

    def visit(item, depth):
        nonlocal nodes
        nodes += 1
        if depth > 32 or nodes > 65536:
            raise ProtocolError("JSON depth/node limit")
        if item is None or type(item) in (bool, int):
            return
        if type(item) is float:
            if not math.isfinite(item):
                raise ProtocolError("non-finite JSON number")
        elif type(item) is str:
            if _utf8_size(item) > MAX_FRAME:
                raise ProtocolError("JSON string limit")
        elif type(item) in (list, tuple):
            for child in item:
                visit(child, depth + 1)
        elif type(item) is dict:
            for key, child in item.items():
                if type(key) is not str or _utf8_size(key) > 4096:
                    raise ProtocolError("JSON object key limit")
                visit(child, depth + 1)
        else:
            raise UnsupportedSdk("non-JSON result type: " + type(item).__name__)

    visit(value, 0)


def _pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ProtocolError("duplicate JSON key")
        result[key] = value
    return result


def _decode(data):
    value = json.loads(data.decode("utf-8"), object_pairs_hook=_pairs,
                       parse_constant=lambda _: (_ for _ in ()).throw(ProtocolError("non-finite number")))
    _check_json(value)
    return value


def _encode(value):
    _check_json(value)
    data = json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode("utf-8")
    if not data or len(data) > MAX_FRAME:
        raise ProtocolError("4 MiB frame limit")
    return struct.pack(">I", len(data)) + data


def _exact(channel, count):
    chunks = bytearray()
    while len(chunks) < count:
        data = channel.recv(count - len(chunks))
        if not data:
            raise EOFError("UDS closed mid-frame")
        chunks.extend(data)
    return bytes(chunks)


def _read(channel):
    size = struct.unpack(">I", _exact(channel, 4))[0]
    if not 0 < size <= MAX_FRAME:
        raise ProtocolError("invalid frame length")
    return _decode(_exact(channel, size))


class Bridge:
    def __init__(self, channel, capabilities):
        self.channel = channel
        self.capabilities = frozenset(capabilities)
        self.call_id = None
        self.source_id = None
        self.host_id = 0
        self.owner_thread = threading.get_ident()

    def begin(self, call_id, source_id):
        self.call_id, self.source_id, self.host_id = call_id, source_id, 0

    def request(self, capability, payload):
        if threading.get_ident() != self.owner_thread:
            raise UnsupportedSdk("background-thread SDK host requests are unsupported")
        if capability not in self.capabilities:
            raise UnsupportedSdk("host capability not implemented: " + capability)
        if self.call_id is None:
            raise UnsupportedSdk("host request outside crawler call")
        self.host_id += 1
        if self.host_id > 128:
            raise ProtocolError("128 host requests per operation")
        self.channel.sendall(_encode({"v": 1, "kind": "host", "id": self.call_id,
                                      "host_id": self.host_id, "capability": capability, "payload": payload}))
        reply = _read(self.channel)
        if (type(reply) is not dict or reply.get("v") != 1 or reply.get("kind") != "hostResult"
                or reply.get("id") != self.call_id or reply.get("host_id") != self.host_id):
            raise ProtocolError("host response identity mismatch")
        if reply.get("ok") is not True:
            raise UnsupportedSdk("host request failed: " + str(reply.get("error", "missing error"))[:1000])
        if "data" not in reply:
            raise ProtocolError("missing host result data")
        return reply["data"]


_BRIDGE = None


def _rpc(capability, payload):
    if _BRIDGE is None:
        raise UnsupportedSdk("worker bridge is not connected")
    return _BRIDGE.request(capability, payload)


class Response:
    """Bounded requests.Response subset backed by one buffered host response.

    The Rust host always bounds and buffers the body.  ``stream=True`` is
    accepted for source compatibility and the iterators below expose that
    already bounded body without opening a second socket or retaining a raw
    transport handle.
    """
    def __init__(self, data):
        if type(data) is not dict or type(data.get("status")) is not int or not 100 <= data["status"] <= 599:
            raise ProtocolError("HTTP host must return status/headers/body_base64")
        self.status_code = data["status"]
        self.status = self.status_code
        headers = data.get("headers")
        if type(headers) is not dict or not all(type(k) is str and type(v) is str for k, v in headers.items()):
            raise ProtocolError("invalid HTTP headers")
        # requests exposes a case insensitive mapping.  Keep the wire payload
        # bounded while accepting the mixed casing used by existing spiders.
        self.headers = _HeaderMap(headers)
        body = data.get("body_base64")
        if type(body) is not str:
            raise ProtocolError("missing HTTP body_base64")
        try:
            self.content = base64.b64decode(body, validate=True)
        except (ValueError, TypeError) as error:
            raise ProtocolError("invalid HTTP base64") from error
        self.encoding = data.get("encoding", "utf-8")
        self.url = data.get("url", "")
        self.cookies = data.get("cookies", {})
        if type(self.encoding) is not str or type(self.url) is not str or type(self.cookies) is not dict:
            raise ProtocolError("invalid HTTP metadata")
        # Common requests.Response attributes used by Pyramid sources.  The
        # host deliberately does not expose redirect history or a raw socket.
        self.history = ()
        self.elapsed = 0
        self.request = None

    @property
    def text(self):
        return self.content.decode(self.encoding, errors="replace")

    @property
    def ok(self):
        return self.status_code < 400

    @property
    def reason(self):
        return _STATUS_REASONS.get(self.status_code, "")

    @property
    def apparent_encoding(self):
        return self.encoding

    @property
    def is_redirect(self):
        return self.status_code in (301, 302, 303, 307, 308) and "location" in self.headers

    @property
    def is_permanent_redirect(self):
        return self.status_code in (301, 308) and "location" in self.headers

    @property
    def links(self):
        # Link header parsing is intentionally bounded to a small mapping.
        # Invalid entries are ignored, matching requests' tolerant behavior.
        value = self.headers.get("link", "")
        links = {}
        for item in value.split(","):
            if ";" not in item or "<" not in item or ">" not in item:
                continue
            target, *params = item.split(";")
            target = target[target.find("<") + 1:target.find(">")].strip()
            if not target:
                continue
            relation = None
            for param in params:
                key, sep, val = param.strip().partition("=")
                if sep and key.lower() == "rel":
                    relation = val.strip().strip('"').split()[0]
                    break
            if relation:
                links[relation] = {"url": target, "rel": relation}
        return links

    def iter_lines(self, chunk_size=512, decode_unicode=False):
        if type(chunk_size) is not int or chunk_size <= 0:
            raise UnsupportedSdk("requests.Response.iter_lines chunk_size must be positive")
        if type(decode_unicode) is not bool:
            raise UnsupportedSdk("requests.Response.iter_lines decode_unicode must be boolean")
        for line in self.content.splitlines():
            yield line.decode(self.encoding, errors="replace") if decode_unicode else line

    def iter_content(self, chunk_size=1, decode_unicode=False):
        if type(chunk_size) is not int or chunk_size <= 0:
            raise UnsupportedSdk("requests.Response.iter_content chunk_size must be positive")
        if type(decode_unicode) is not bool:
            raise UnsupportedSdk("requests.Response.iter_content decode_unicode must be boolean")
        for offset in range(0, len(self.content), chunk_size):
            chunk = self.content[offset:offset + chunk_size]
            yield chunk.decode(self.encoding, errors="replace") if decode_unicode else chunk

    def json(self):
        return _decode(self.content)

    def raise_for_status(self):
        if self.status_code >= 400:
            raise RuntimeError("HTTP status " + str(self.status_code))

    def __bool__(self):
        return self.ok

    def close(self):
        return None

    def __getattr__(self, name):
        raise UnsupportedSdk("requests.Response." + name + " is not implemented")


_STATUS_REASONS = {
    200: "OK", 201: "Created", 202: "Accepted", 204: "No Content",
    301: "Moved Permanently", 302: "Found", 304: "Not Modified",
    400: "Bad Request", 401: "Unauthorized", 403: "Forbidden",
    404: "Not Found", 408: "Request Timeout", 429: "Too Many Requests",
    500: "Internal Server Error", 502: "Bad Gateway", 503: "Service Unavailable",
}


class _HeaderMap(dict):
    """Small case insensitive header map compatible with requests access."""
    @staticmethod
    def _key(key):
        return key.casefold() if type(key) is str else key

    def __getitem__(self, key):
        wanted = self._key(key)
        for actual, value in dict.items(self):
            if self._key(actual) == wanted:
                return value
        raise KeyError(key)

    def get(self, key, default=None):
        try:
            return self[key]
        except KeyError:
            return default

    def __contains__(self, key):
        try:
            self[key]
            return True
        except KeyError:
            return False


def _http(method, url, params=None, data=None, json=None, headers=None, cookies=None,
          timeout=15, verify=True, stream=False, allow_redirects=True, auth=None, **unknown):
    if unknown or type(stream) is not bool or type(url) is not str:
        raise UnsupportedSdk("HTTP extra requests options are not implemented")
    if type(timeout) not in (int, float) or not math.isfinite(timeout) or not 0 < timeout <= 60:
        raise UnsupportedSdk("HTTP timeout must be scalar in (0,60], also capped by Rust deadline")
    if type(verify) is not bool or type(allow_redirects) is not bool:
        raise UnsupportedSdk("HTTP certificate path/non-boolean redirect option is unsupported")
    headers = dict(headers or {})
    if auth is not None:
        if type(auth) not in (tuple, list) or len(auth) != 2 or any(type(value) is not str for value in auth):
            raise UnsupportedSdk("HTTP auth must be a username/password pair")
        if any(value.encode("utf-8").find(b"\x00") >= 0 for value in auth):
            raise UnsupportedSdk("HTTP auth contains a NUL byte")
        token = base64.b64encode((auth[0] + ":" + auth[1]).encode("utf-8")).decode("ascii")
        headers.setdefault("Authorization", "Basic " + token)
    if isinstance(data, bytes):
        data = {"body_base64": base64.b64encode(data).decode("ascii")}
    return Response(_rpc("http", {"method": method, "url": url, "params": params, "data": data,
                                   "json": json, "headers": headers, "cookies": cookies or {},
                                   "timeout": timeout, "verify": verify, "allow_redirects": allow_redirects}))


def _get(url, **kwargs):
    return _http("GET", url, **kwargs)


def _post(url, data=None, json=None, **kwargs):
    return _http("POST", url, data=data, json=json, **kwargs)


def _head(url, **kwargs):
    return _http("HEAD", url, **kwargs)


def _put(url, data=None, json=None, **kwargs):
    return _http("PUT", url, data=data, json=json, **kwargs)


def _delete(url, **kwargs):
    return _http("DELETE", url, **kwargs)


def _options(url, **kwargs):
    return _http("OPTIONS", url, **kwargs)


def _patch(url, data=None, json=None, **kwargs):
    return _http("PATCH", url, data=data, json=json, **kwargs)


class Session:
    """Bounded requests.Session compatibility for sources that reuse headers.

    Connections remain owned by the Rust host.  The session only carries the
    requests level defaults that are commonly used by Spider implementations.
    """
    def __init__(self):
        self.headers = {}
        self.cookies = {}

    def request(self, method, url, **kwargs):
        headers = dict(self.headers)
        headers.update(kwargs.pop("headers", {}) or {})
        cookies = dict(self.cookies)
        cookies.update(kwargs.pop("cookies", {}) or {})
        return _http(method, url, headers=headers, cookies=cookies, **kwargs)

    def get(self, url, **kwargs):
        return self.request("GET", url, **kwargs)

    def post(self, url, data=None, json=None, **kwargs):
        return self.request("POST", url, data=data, json=json, **kwargs)

    def head(self, url, **kwargs):
        return self.request("HEAD", url, **kwargs)

    def put(self, url, data=None, json=None, **kwargs):
        return self.request("PUT", url, data=data, json=json, **kwargs)

    def delete(self, url, **kwargs):
        return self.request("DELETE", url, **kwargs)

    def options(self, url, **kwargs):
        return self.request("OPTIONS", url, **kwargs)

    def patch(self, url, data=None, json=None, **kwargs):
        return self.request("PATCH", url, data=data, json=json, **kwargs)

    def close(self):
        return None

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, traceback):
        self.close()
        return False


class DomNode:
    def __init__(self, content):
        if type(content) is not str:
            raise UnsupportedSdk("HTML expects a Unicode string")
        self.content = content

    def xpath(self, expression):
        result = _rpc("dom.xpath", {"html": self.content, "expression": expression})
        if type(result) is not list or any(type(v) not in (str, int, float, bool) for v in result):
            raise UnsupportedSdk("DOM xpath supports scalar lists, not lxml element handles")
        return result

    def __getattr__(self, name):
        raise UnsupportedSdk("lxml element operation not implemented: " + name)


class HtmlParser:
    def __init__(self, MY_URL=""):
        self.MY_URL = MY_URL

    def pdfh(self, html, parse, base_url=""):
        return _rpc("dom.pdfh", {"html": html, "parse": parse, "base_url": base_url})

    def pdfa(self, html, parse):
        return _rpc("dom.pdfa", {"html": html, "parse": parse})

    def pd(self, html, parse, base_url=""):
        return self.pdfh(html, parse, base_url or self.MY_URL)

    def pjfh(self, html, parse, add_url=False):
        return _rpc("dom.jsonpath", {"json": html, "parse": parse, "mode": "first",
                                     "base_url": self.MY_URL if add_url else ""})

    def pj(self, html, parse):
        return self.pjfh(html, parse, True)

    def pjfa(self, html, parse):
        return _rpc("dom.jsonpath", {"json": html, "parse": parse, "mode": "array", "base_url": ""})

    def __getattr__(self, name):
        raise UnsupportedSdk("base.htmlParser.jsoup." + name + " is not implemented")


class Spider:
    """Pyramid signatures/helpers. Each source has its OWN instance, not a global singleton."""
    def __init__(self):
        self.extend = ""

    def setExtendInfo(self, extend):
        self.extend = extend

    def getDependence(self):
        return []

    def init(self, extend=""):
        # Match the Java Spider base class.  Concrete sources may override
        # this hook, while a source that only implements a subset of the
        # crawler API still receives safe legacy defaults.
        self.extend = extend

    def homeContent(self, filter=False):
        return ""

    def homeVideoContent(self):
        return ""

    def categoryContent(self, tid, pg, filter=False, extend=None):
        return ""

    def detailContent(self, ids):
        return ""

    def searchContent(self, key, quick=False):
        return ""

    def playerContent(self, flag, id, vipFlags=None):
        return ""

    def liveContent(self, url):
        return ""

    def localProxy(self, param):
        return None

    def isVideoFormat(self, url):
        if type(url) is not str or not url.strip():
            return False
        # Match the legacy Spider helper's purpose without making a network
        # request.  Query and fragment components are ignored and the suffix
        # comparison is case insensitive.
        path = url.split("?", 1)[0].split("#", 1)[0].rstrip().lower()
        return path.endswith((
            ".m3u8", ".m3u", ".mpd", ".mp4", ".m4v", ".mkv", ".webm",
            ".mov", ".avi", ".flv", ".ts", ".m2ts", ".wmv", ".rm", ".rmvb",
            ".mpeg", ".mpg", ".3gp",
        ))

    def manualVideoCheck(self):
        return False

    def action(self, action):
        return None

    def destroy(self):
        return None

    def getName(self):
        return ""

    def loadModule(self, name, fileName=None):
        if fileName is not None:
            raise UnsupportedSdk("loadModule disk paths are not supported; declare source modules")
        return _active_source().load_module(name)

    def loadSpider(self, name):
        return _active_source().load_spider(name)

    def regStr(self, src, reg=None, group=1):
        if reg is None:
            return ""
        match = None
        try:
            match = re.search(reg, src)
        except Exception:
            pass
        if not match:
            try:
                match = re.search(src, reg)
            except Exception:
                pass
        return match.group(group) if match else ""

    def removeHtmlTags(self, src):
        return re.sub(r"<.*?>", "", src)

    def cleanText(self, src):
        return re.sub("[\U0001F600-\U0001F64F\U0001F300-\U0001F5FF\U0001F680-\U0001F6FF\U0001F1E0-\U0001F1FF]", "", src)

    def fetch(self, url, **kwargs):
        response = _get(url, **kwargs)
        response.encoding = "utf-8"
        return response

    def post(self, url, data=None, **kwargs):
        if kwargs.get("headers"):
            kwargs["headers"] = {k: ("DefaultValue" if v.strip().startswith("<!DOCTYPE html>") else v.strip())
                                  for k, v in kwargs["headers"].items()}
        response = _post(url, data=data, **kwargs)
        response.encoding = "utf-8"
        return response

    def postJson(self, url, json, headers=None, cookies=None):
        return self.post(url, json=json, headers=headers, cookies=cookies)

    def html(self, content):
        return DomNode(content)

    def xpText(self, root, expr):
        values = root.xpath(expr)
        return values[0] if values else ""

    def str2json(self, content):
        return _decode(content.encode("utf-8"))

    def json2str(self, content):
        _check_json(content)
        return json.dumps(content, ensure_ascii=False, allow_nan=False)

    def getProxyUrl(self, local=True):
        result = _rpc("proxy.url", {"local": local})
        if type(result) is not str or not result:
            raise ProtocolError("host proxy.url must return an actual nonempty URL")
        return result

    def log(self, message):
        _rpc("log", {"message": message})

    def getCache(self, key):
        return _rpc("cache", {"operation": "get", "key": key})

    def setCache(self, key, value):
        return _rpc("cache", {"operation": "set", "key": key, "value": value})

    def delCache(self, key):
        return _rpc("cache", {"operation": "delete", "key": key})


_ACTIVE = None


def _active_source():
    if _ACTIVE is None:
        raise UnsupportedSdk("no active source")
    return _ACTIVE


def _missing(module):
    def get(name):
        if name.startswith("__"):
            raise AttributeError(name)
        raise UnsupportedSdk(module + "." + name + " is not implemented")
    return get


def _install_sdk():
    def module(name, **attributes):
        value = types.ModuleType(name)
        value.__dict__.update(attributes)
        value.__getattr__ = _missing(name)
        sys.modules[name] = value
        return value

    base = module("base")
    base.__path__ = []
    base.spider = module("base.spider", Spider=Spider)
    base.htmlParser = module("base.htmlParser", jsoup=HtmlParser)
    # No fake 127.0.0.1:9978 server or hard-coded TCP binding.
    class Proxy:
        def getUrl(self, local=True):
            return Spider.getProxyUrl(self, local)
        def getPort(self):
            value = self.getUrl(True)
            marker = value.rsplit(":", 1)[-1].split("/", 1)[0]
            if marker.isdigit() and 0 < int(marker) <= 65535:
                return int(marker)
            raise UnsupportedSdk("proxy URL does not expose a TCP port")
    base.localProxy = module("base.localProxy", Proxy=Proxy)
    module("requests", get=_get, post=_post, head=_head, put=_put, delete=_delete,
           options=_options, patch=_patch,
           request=_http, Session=Session, Response=Response)
    lxml = module("lxml")
    lxml.__path__ = []
    lxml.etree = module("lxml.etree", HTML=DomNode)
    module("tvbox_host", request=_rpc,
           crypto=lambda operation, payload: _rpc("crypto", {"operation": operation, "payload": payload}),
           dom=lambda operation, payload: _rpc("dom." + operation, payload),
           req=lambda url, **kwargs: _get(url, **kwargs))

    class BlockCrypto(importlib.abc.MetaPathFinder):
        def find_spec(self, fullname, path=None, target=None):
            if fullname.split(".")[0] in ("Crypto", "Cryptodome", "chaquopy", "java"):
                raise UnsupportedSdk(fullname + " is not implemented; use tvbox_host crypto/host capabilities")
            return None
    sys.meta_path.insert(0, BlockCrypto())


class Source:
    def __init__(self, spec):
        self.spec = spec
        self.modules = {}
        self.spiders = {}
        self.initialized = False
        self.specs = {m["name"]: m for m in [spec["module"]] + spec["dependencies"]}
        self.main_name = spec["module"]["name"]
        self.main = None

    def load_module(self, name):
        if type(name) is not str or name not in self.specs:
            raise UnsupportedSdk("source module is not explicitly declared: " + str(name))
        if name in self.modules:
            return self.modules[name]
        spec = self.specs[name]
        # Never put a source directory on sys.path; imports resolve source-local
        # declared modules via this module's own builtins instead of sys.modules.
        identity = "_tvbox_" + hashlib.sha256(self.spec["source_id"].encode()).hexdigest()[:24] + "_" + name
        value = types.ModuleType(identity)
        self.modules[name] = value
        original_import = builtins.__import__
        def source_import(module_name, globals=None, locals=None, fromlist=(), level=0):
            if level:
                # Source bundles declare every module explicitly.  Resolve
                # one-level relative imports inside that bundle without
                # exposing the source directory through sys.path.  Most
                # crawlers use either ``from .common import Foo`` or
                # ``from . import common``.  Deeper package traversal cannot
                # be represented by the flat declaration and stays explicit.
                if level != 1:
                    raise UnsupportedSdk("nested relative imports in source modules are unsupported")
                relative_name = module_name or ""
                if relative_name and relative_name not in self.specs:
                    relative_name = relative_name.rsplit(".", 1)[-1]
                if relative_name:
                    if relative_name not in self.specs:
                        raise UnsupportedSdk("relative source module is not explicitly declared: " + relative_name)
                    return self.load_module(relative_name)
                package = types.ModuleType(identity + "_package")
                package.__path__ = []
                for item in fromlist or ():
                    if item in self.specs:
                        setattr(package, item, self.load_module(item))
                return package
            if module_name in self.specs:
                return self.load_module(module_name)
            return original_import(module_name, globals, locals, fromlist, level)
        local_builtins = dict(vars(builtins))
        local_builtins["__import__"] = source_import
        value.__dict__.update({
            "__builtins__": local_builtins,
            "__file__": identity + ".py",
            "__package__": name,
            "__tvbox_module_name__": name,
        })
        try:
            exec(compile(spec["code"], value.__file__, "exec"), value.__dict__)
        except BaseException:
            self.modules.pop(name, None)
            raise
        return value

    def load_spider(self, name):
        if name not in self.spiders:
            module = self.load_module(name)
            factory = getattr(module, "Spider", None)
            if not callable(factory):
                raise UnsupportedSdk("declared source module must export Spider")
            self.spiders[name] = factory()
        return self.spiders[name]

    def configure(self):
        self.main = self.load_spider(self.main_name)
        self.main.siteKey = self.spec["source_id"]
        if not callable(getattr(self.main, "setExtendInfo", None)):
            raise UnsupportedSdk("Spider must implement/inherit setExtendInfo")
        self.main.setExtendInfo(self.spec["module"]["extend"])
        return {"configured": True}

    def call(self, method, args):
        _validate_args(method, args)
        if method == "init":
            self.initialized = False
            extend = args[0] if args else self.spec["module"]["extend"]
            self.main.setExtendInfo(extend)
            get_dependencies = getattr(self.main, "getDependence", None)
            if not callable(get_dependencies):
                raise UnsupportedSdk("Spider must implement/inherit getDependence")
            dependencies = get_dependencies()
            if type(dependencies) is not list or len(dependencies) > 15 or any(type(n) is not str for n in dependencies):
                raise UnsupportedSdk("getDependence must return at most 15 declared module names")
            objects = []
            for name in dependencies:
                if name == self.main_name:
                    raise UnsupportedSdk("self dependency is unsupported")
                obj = self.load_spider(name)
                obj.setExtendInfo(self.specs[name]["extend"])
                objects.append(obj)
            self.initialized = False
            self.main.init(objects if objects else extend)
            self.initialized = True
            return {"initialized": True}
        if not self.initialized:
            raise UnsupportedSdk("source must successfully init before crawler calls")
        names = {"home": "homeContent", "homeVideo": "homeVideoContent", "category": "categoryContent",
                 "detail": "detailContent", "search": "searchContent", "player": "playerContent",
                 "live": "liveContent", "proxy": "localProxy"}
        target = getattr(self.main, names[method], None)
        if not callable(target):
            raise UnsupportedSdk("crawler does not implement " + names[method])
        # app.py/runner.py use the two-argument search convention. An explicitly
        # supplied page is only passed to crawlers whose bound signature accepts it.
        if method == "search" and len(args) == 3:
            try:
                inspect.signature(target).bind(*args)
            except TypeError as error:
                raise UnsupportedSdk("crawler searchContent does not support page") from error
        result = target(*args)
        if result is None:
            raise UnsupportedSdk(names[method] + " returned None, not a crawler result")
        if method == "proxy":
            return _proxy_result(result)
        if method != "live" and type(result) not in (dict, list):
            raise UnsupportedSdk(names[method] + " must return a JSON object or array")
        _check_json(result)
        return result


def _proxy_result(result):
    if type(result) not in (list, tuple) or len(result) not in (3, 4, 5):
        raise UnsupportedSdk("localProxy must return [status, mime, body[, headers[, base64_flag]]]")
    status, mime, body = result[:3]
    headers = result[3] if len(result) >= 4 and result[3] is not None else {}
    encoded = False
    if len(result) == 5:
        if type(result[4]) not in (bool, int) or result[4] not in (0, 1):
            raise UnsupportedSdk("localProxy base64 flag must be 0 or 1")
        encoded = bool(result[4])
    if (type(status) is not int or not 100 <= status <= 599 or type(mime) is not str
            or type(headers) is not dict or any(type(k) is not str or type(v) is not str for k, v in headers.items())):
        raise UnsupportedSdk("invalid localProxy status/mime/headers")
    if body is None:
        body = b""  # Existing PythonSpider.getStream convention for an explicitly empty body.
    if type(body) is str:
        if encoded:
            body = body.split("base64,", 1)[-1]
            try:
                body = base64.b64decode("".join(body.split()), validate=True)
            except (ValueError, TypeError) as error:
                raise ProtocolError("invalid localProxy encoded body") from error
        else:
            body = body.encode("utf-8")
    if type(body) is not bytes:
        raise UnsupportedSdk("localProxy body must be bytes or Unicode")
    if len(body) > (MAX_FRAME // 4) * 3 - 4096:
        raise ProtocolError("proxy body exceeds framed base64 limit")
    return {"status": status, "mime": mime, "body_base64": base64.b64encode(body).decode("ascii"), "headers": headers}


def _validate_args(method, args):
    if type(args) is not list:
        raise ProtocolError("args must be an array")
    strings = lambda item: type(item) is list and len(item) <= 1024 and all(type(v) is str for v in item)
    valid = False
    if method == "init":
        valid = not args or (len(args) == 1 and type(args[0]) is str)
    elif method == "home":
        valid = len(args) == 1 and type(args[0]) is bool
    elif method == "homeVideo":
        valid = not args
    elif method == "category":
        valid = len(args) == 4 and type(args[0]) is str and type(args[1]) is str and type(args[2]) is bool and type(args[3]) is dict
    elif method == "detail":
        valid = len(args) == 1 and strings(args[0])
    elif method == "search":
        valid = len(args) in (2, 3) and type(args[0]) is str and type(args[1]) is bool and (len(args) == 2 or type(args[2]) is str)
    elif method == "player":
        valid = len(args) == 3 and type(args[0]) is str and type(args[1]) is str and strings(args[2])
    elif method == "live":
        valid = len(args) == 1 and type(args[0]) is str
    elif method == "proxy":
        valid = len(args) == 1 and type(args[0]) is dict
    if not valid:
        raise UnsupportedSdk("arguments/method do not match Pyramid signatures")


def _validate_source(spec):
    if type(spec) is not dict or set(spec) != {"source_id", "module", "dependencies"}:
        raise ProtocolError("invalid source DTO")
    source_id = spec["source_id"]
    if type(source_id) is not str or not 0 < _utf8_size(source_id) <= 256 or any(ord(c) < 32 or 127 <= ord(c) <= 159 for c in source_id):
        raise ProtocolError("invalid source id")
    dependencies = spec["dependencies"]
    if type(dependencies) is not list or len(dependencies) > 15:
        raise ProtocolError("source dependency count bound")
    names = set()
    size = _utf8_size(source_id)
    for module in [spec["module"]] + dependencies:
        if type(module) is not dict or set(module) != {"name", "code", "extend"}:
            raise ProtocolError("invalid module DTO")
        name, code, extend = module["name"], module["code"], module["extend"]
        if (type(name) is not str or not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]{0,127}", name)
                or name in names or name in RESERVED or type(code) is not str or not code
                or type(extend) is not str):
            raise ProtocolError("invalid module name/code/extend")
        names.add(name)
        if _utf8_size(code) > MAX_MODULE or _utf8_size(extend) > 65536:
            raise ProtocolError("module/extend limit")
        size += _utf8_size(name) + _utf8_size(code) + _utf8_size(extend)
    if size > MAX_SOURCE:
        raise ProtocolError("2 MiB source bound")
    return size


def _deny_network(event, args):
    # Existing authenticated UDS channel is already connected. All NEW sockets,
    # direct DNS/connect/bind attempts (requests/urllib/native extensions) fail.
    # This audit hook is defense-in-depth, not an adversarial OS sandbox.
    if event in {"socket.__new__", "socket.connect", "socket.bind", "socket.getaddrinfo",
                 "socket.gethostbyname", "socket.gethostbyaddr", "socket.sendto"}:
        raise UnsupportedSdk("direct networking is disabled; use host HTTP capability")


def serve(channel, capabilities):
    global _BRIDGE, _ACTIVE
    _BRIDGE = Bridge(channel, capabilities)
    sources = {}
    config_bytes = 0
    while True:
        message = _read(channel)
        if (type(message) is not dict or message.get("v") != 1 or type(message.get("id")) is not int
                or not 0 < message["id"] < 2 ** 64):
            raise ProtocolError("invalid envelope")
        call_id = message["id"]
        source_id = None
        try:
            if message.get("kind") == "configure":
                if set(message) != {"v", "kind", "id", "source"}:
                    raise ProtocolError("invalid configure envelope")
                spec = message["source"]
                size = _validate_source(spec)
                source_id = spec["source_id"]
                _BRIDGE.begin(call_id, source_id)
                if source_id in sources:
                    raise ProtocolError("source identity already configured")
                if len(sources) >= MAX_SOURCES or config_bytes + size > MAX_CONFIG:
                    raise ProtocolError("worker source/config bound")
                source = Source(spec)
                _ACTIVE = source
                result = source.configure()
                sources[source_id] = source
                config_bytes += size
            elif message.get("kind") == "call":
                if set(message) != {"v", "kind", "id", "source_id", "method", "args"}:
                    raise ProtocolError("invalid call envelope")
                source_id = message["source_id"]
                if type(source_id) is not str or source_id not in sources:
                    raise ProtocolError("unknown source identity")
                _BRIDGE.begin(call_id, source_id)
                _ACTIVE = sources[source_id]
                result = _ACTIVE.call(message["method"], message["args"])
            else:
                raise ProtocolError("unexpected message kind")
            channel.sendall(_encode({"v": 1, "kind": "result", "id": call_id, "ok": True, "data": result}))
        except (Exception, SystemExit) as error:
            # Encoding errors remain bounded and never masquerade as success.
            text = (type(error).__name__ + ": " + str(error))[:1000]
            channel.sendall(_encode({"v": 1, "kind": "result", "id": call_id, "ok": False,
                                     "unsupported": isinstance(error, UnsupportedSdk),
                                     "protocol": isinstance(error, ProtocolError), "error": text}))
            if isinstance(error, ProtocolError):
                return  # Protocol state is not reusable after a violation.
        finally:
            _ACTIVE = None
            _BRIDGE.call_id = None


def main():
    if not sys.flags.isolated or not sys.flags.no_site or not sys.flags.dont_write_bytecode:
        raise RuntimeError("worker requires isolated CPython -I -S -B")
    if len(sys.argv) != 3 or not hasattr(socket, "AF_UNIX"):
        raise RuntimeError("worker requires UDS path and private nonce file")
    socket_path, nonce_path = sys.argv[1:]
    if not os.path.isabs(socket_path) or not os.path.isabs(nonce_path):
        raise RuntimeError("absolute app-owned socket/nonce paths required")
    with open(nonce_path, "rb") as handle:
        nonce = handle.read(65)
    if len(nonce) != 64 or not re.fullmatch(b"[0-9a-f]{64}", nonce):
        raise RuntimeError("invalid nonce")
    channel = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    channel.connect(socket_path)
    channel.sendall(_encode({"v": 1, "kind": "hello", "nonce": nonce.decode("ascii")}))
    ready = _read(channel)
    if type(ready) is not dict or set(ready) != {"v", "kind", "capabilities", "paths"} or ready["v"] != 1 or ready["kind"] != "ready":
        raise ProtocolError("invalid authenticated ready handshake")
    known = {"http", "dom.xpath", "dom.pdfh", "dom.pdfa", "dom.jsonpath", "crypto", "proxy.url", "cache", "log"}
    capabilities, paths = ready["capabilities"], ready["paths"]
    if type(capabilities) is not list or len(capabilities) > 9 or any(type(c) is not str or c not in known for c in capabilities) or len(set(capabilities)) != len(capabilities):
        raise ProtocolError("invalid capabilities")
    if type(paths) is not list or len(paths) > 16:
        raise ProtocolError("dependency path count bound")
    for path in paths:
        if type(path) is not str or _utf8_size(path) > 4096 or not os.path.isabs(path) or not os.path.isdir(path):
            raise ProtocolError("invalid explicit dependency path")
        if path not in sys.path:
            sys.path.append(path)
    _install_sdk()
    sys.addaudithook(_deny_network)
    try:
        serve(channel, capabilities)
    finally:
        channel.close()


if __name__ == "__main__":
    main()
