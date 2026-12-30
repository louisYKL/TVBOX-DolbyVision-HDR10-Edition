"""Unit fixtures only: no OS sockets/process isolation/Android integration claims.
Run: <parent-supplied-python> -I -S -B python_uds_tests.py python_uds_worker.py
"""
import base64
import importlib.util
import json
import struct
import sys
import unittest

spec = importlib.util.spec_from_file_location("tvbox_worker_unit", sys.argv.pop(1))
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)
w._install_sdk()


class ChannelFixture:
    def __init__(self, messages=(), host=None, chunk=13):
        self.incoming = bytearray(b"".join(w._encode(m) for m in messages))
        self.messages = []
        self.host = host
        self.chunk = chunk

    def recv(self, count):
        count = min(count, self.chunk, len(self.incoming))
        data = bytes(self.incoming[:count])
        del self.incoming[:count]
        return data

    def sendall(self, frame):
        size = struct.unpack(">I", frame[:4])[0]
        assert size == len(frame) - 4
        message = w._decode(frame[4:])
        self.messages.append(message)
        if message["kind"] == "host" and self.host:
            response = {"v": 1, "kind": "hostResult", "id": message["id"],
                        "host_id": message["host_id"], "ok": True, "data": self.host(message)}
            self.incoming[:0] = w._encode(response)


def source(source_id="a", name="crawler", code=None, extend="EXT", dependencies=None):
    return {"source_id": source_id, "module": {"name": name, "code": code or CODE, "extend": extend},
            "dependencies": dependencies or []}


CODE = '''from base.spider import Spider as Base
class Spider(Base):
    def init(self, extend=""):
        self.count = 0
        self.value = extend
    def homeContent(self, filter):
        self.count += 1
        return {"count":self.count,"value":self.value,"filter":filter}
    def homeVideoContent(self): return {"list":[]}
    def categoryContent(self, tid, pg, filter, extend): return {"args":[tid,pg,filter,extend]}
    def detailContent(self, ids): return {"ids":ids}
    def searchContent(self, key, quick, pg="1"): return {"args":[key,quick,pg]}
    def playerContent(self, flag, id, vipFlags): return {"args":[flag,id,vipFlags]}
    def liveContent(self, url): return "LIVE:"+url
    def localProxy(self, param): return [206,"application/octet-stream",b"\\x00\\xff",{"X-Test":"ok"}]
'''


def configure(spec, call_id=1):
    return {"v": 1, "kind": "configure", "id": call_id, "source": spec}


def call(method, args, call_id=2, source_id="a"):
    return {"v": 1, "kind": "call", "id": call_id, "source_id": source_id, "method": method, "args": args}


def run(messages, capabilities=(), host=None):
    channel = ChannelFixture(messages, host)
    try:
        w.serve(channel, capabilities)
    except EOFError:
        pass
    return channel.messages


class WorkerUnits(unittest.TestCase):
    def test_pyramid_all_nine_methods_and_binary_proxy(self):
        output = run([configure(source()), call("init", []), call("home", [True]),
                      call("homeVideo", []), call("category", ["t", "2", True, {"x": "y"}]),
                      call("detail", [["a", "b"]]), call("search", ["q", False]),
                      call("search", ["q", False, "3"]), call("player", ["f", "id", ["vip"]]),
                      call("live", ["url"]), call("proxy", [{"id": "a"}])])
        self.assertTrue(all(m["ok"] for m in output))
        self.assertEqual(output[2]["data"], {"count": 1, "value": "EXT", "filter": True})
        self.assertEqual(output[4]["data"]["args"], ["t", "2", True, {"x": "y"}])
        self.assertEqual(output[6]["data"]["args"], ["q", False, "1"])
        self.assertEqual(output[7]["data"]["args"], ["q", False, "3"])
        self.assertEqual(output[9]["data"], "LIVE:url")
        self.assertEqual(base64.b64decode(output[10]["data"]["body_base64"]), b"\x00\xff")

    def test_state_is_persistent_and_source_identity_is_separate(self):
        output = run([configure(source("a")), configure(source("b", extend="B")),
                      call("init", []), call("init", [], source_id="b"), call("home", [False]),
                      call("home", [False], source_id="b"), call("home", [False])])
        self.assertEqual([o["data"]["count"] for o in output[4:]], [1, 1, 2])
        self.assertEqual(output[5]["data"]["value"], "B")

    def test_declared_dependencies_import_loadspider_and_init_list(self):
        dep = {"name": "dep", "code": "from base.spider import Spider\nVALUE=7", "extend": "DEP"}
        code = '''from base.spider import Spider as Base
from dep import VALUE
class Spider(Base):
    def getDependence(self): return ["dep"]
    def init(self, extend): self.dependency = extend[0]
    def homeContent(self, filter):
        return {"value":VALUE,"extend":self.dependency.extend,"same":self.loadSpider("dep") is self.dependency}
'''
        output = run([configure(source(code=code, dependencies=[dep])), call("init", []), call("home", [False])])
        self.assertEqual(output[-1]["data"], {"value": 7, "extend": "DEP", "same": True})

    def test_uninitialized_missing_and_none_methods_fail_explicitly(self):
        output = run([configure(source()), call("home", [False])])
        self.assertTrue(output[-1]["unsupported"])
        code = "from base.spider import Spider as Base\nclass Spider(Base):\n def init(self, extend): pass\n def homeContent(self, filter): pass"
        output = run([configure(source(code=code)), call("init", []), call("home", [False]), call("homeVideo", [])])
        self.assertTrue(all(not o["ok"] and o["unsupported"] for o in output[-2:]))

    def test_http_dom_crypto_proxy_and_cache_are_host_requests(self):
        code = '''from base.spider import Spider as Base
import requests
from tvbox_host import crypto
class Spider(Base):
    def init(self, extend): pass
    def homeContent(self, filter):
        rsp = requests.get("https://fixture.invalid/",timeout=1)
        text = self.xpText(self.html(rsp.text),"//text()")
        return {"status":rsp.status_code,"text":text,"crypto":crypto("sha256",{"text":"a"}),
                "cache":self.getCache("key"),"proxy":self.getProxyUrl()}
'''
        responses = {"http": {"status": 200, "headers": {}, "body_base64": "PGI+eDwvYj4="},
                     "dom.xpath": ["x"], "crypto": "digest", "cache": "stored", "proxy.url": "app-proxy://a"}
        output = run([configure(source(code=code)), call("init", []), call("home", [False])],
                     responses.keys(), lambda message: responses[message["capability"]])
        hosts = [o for o in output if o["kind"] == "host"]
        self.assertEqual([h["capability"] for h in hosts], list(responses))
        self.assertEqual([h["host_id"] for h in hosts], [1, 2, 3, 4, 5])
        self.assertEqual(output[-1]["data"], {"status": 200, "text": "x", "crypto": "digest", "cache": "stored", "proxy": "app-proxy://a"})

    def test_unadvertised_sdk_is_not_fake_success(self):
        code = "from base.spider import Spider as Base\nclass Spider(Base):\n def init(self, extend): pass\n def homeContent(self, filter): return self.fetch('https://fixture.invalid').json()"
        output = run([configure(source(code=code)), call("init", []), call("home", [False])])
        self.assertFalse(output[-1]["ok"])
        self.assertIn("not implemented: http", output[-1]["error"])
        self.assertFalse(any(o["kind"] == "host" for o in output))
        with self.assertRaises(w.UnsupportedSdk):
            __import__("Crypto.Cipher")

    def test_strict_signatures_and_search_page_not_silently_discarded(self):
        with self.assertRaises(w.UnsupportedSdk):
            w._validate_args("category", ["t", 1, False, {}])
        code = CODE.replace('def searchContent(self, key, quick, pg="1"): return {"args":[key,quick,pg]}',
                            'def searchContent(self, key, quick): return {"args":[key,quick]}')
        output = run([configure(source(code=code)), call("init", []), call("search", ["q", False, "2"])])
        self.assertTrue(output[-1]["unsupported"])

    def test_bounds_frames_duplicate_keys_depth_types_and_config(self):
        c = ChannelFixture()
        c.incoming = bytearray(struct.pack(">I", w.MAX_FRAME + 1))
        with self.assertRaises(w.ProtocolError): w._read(c)
        with self.assertRaises(w.ProtocolError): w._decode(b'{"a":1,"a":2}')
        with self.assertRaises(w.ProtocolError): w._encode({"value": float("nan")})
        value = None
        for _ in range(34): value = [value]
        with self.assertRaises(w.ProtocolError): w._encode(value)
        with self.assertRaises(w.ProtocolError): w._encode([None] * 65536)
        with self.assertRaises(w.UnsupportedSdk): w._encode({"body": b"bytes"})
        bad = source(); bad["module"]["name"] = "../escape"
        with self.assertRaises(w.ProtocolError): w._validate_source(bad)
        bad = source(); bad["module"]["code"] = "x" * (w.MAX_MODULE + 1)
        with self.assertRaises(w.ProtocolError): w._validate_source(bad)

    def test_host_response_identity_is_verified(self):
        channel = ChannelFixture([{"v": 1, "kind": "hostResult", "id": 999, "host_id": 1, "ok": True, "data": {}}])
        bridge = w.Bridge(channel, ["http"])
        bridge.begin(1, "a")
        with self.assertRaises(w.ProtocolError): bridge.request("http", {})

    def test_host_request_limit_and_error_framing(self):
        channel = ChannelFixture(host=lambda _: {})
        bridge = w.Bridge(channel, ["http"]); bridge.begin(1, "a")
        for _ in range(128): bridge.request("http", {})
        with self.assertRaises(w.ProtocolError): bridge.request("http", {})
        code = "raise RuntimeError('x'*100000)"
        output = run([configure(source(code=code))])
        self.assertFalse(output[0]["ok"])
        self.assertLessEqual(len(output[0]["error"].encode()), 4000)

    def test_source_capacity_and_duplicate_configuration_are_protocol_errors(self):
        output = run([configure(source(str(i))) for i in range(17)])
        self.assertEqual(len(output), 17)
        self.assertTrue(output[-1]["protocol"])
        output = run([configure(source()), configure(source())])
        self.assertTrue(output[-1]["protocol"])

    def test_direct_networking_audit_policy_rejects_socket_and_dns(self):
        for event in ["socket.__new__", "socket.connect", "socket.bind", "socket.getaddrinfo"]:
            with self.assertRaises(w.UnsupportedSdk): w._deny_network(event, ())
        w._deny_network("open", ())

    def test_proxy_optional_base64_flag_matches_pythonspider(self):
        result = w._proxy_result([200, "image/png", "data:image/png;base64,AP8=", None, 1])
        self.assertEqual(base64.b64decode(result["body_base64"]), b"\x00\xff")
        self.assertEqual(result["headers"], {})
        self.assertEqual(w._proxy_result([204, "text/plain", None])["body_base64"], "")
        with self.assertRaises(w.UnsupportedSdk): w._proxy_result([200, "x", "AA==", {}, 2])

    def test_proxy_invalid_body_and_http_invalid_host_data_are_errors(self):
        with self.assertRaises(w.UnsupportedSdk): w._proxy_result([200, "text/plain", object()])
        with self.assertRaises(w.ProtocolError): w.Response({"status": 200, "headers": {}, "body_base64": "bad!"})
        with self.assertRaises(w.UnsupportedSdk): w.DomNode("x").getparent()

    def test_spider_video_format_helper_handles_urls_and_query_strings(self):
        spider = w.Spider()
        self.assertTrue(spider.isVideoFormat("https://cdn.invalid/movie.MP4?token=x"))
        self.assertTrue(spider.isVideoFormat("https://cdn.invalid/live.m3u8#now"))
        self.assertFalse(spider.isVideoFormat("https://cdn.invalid/page.html"))
        self.assertFalse(spider.isVideoFormat(None))

    def test_response_headers_and_bounded_content_iteration_match_requests(self):
        response = w.Response({"status": 200, "headers": {"Content-Type": "text/plain"},
                               "body_base64": base64.b64encode(b"abcdef").decode("ascii")})
        self.assertEqual(response.headers["content-type"], "text/plain")
        self.assertEqual(response.headers.get("CONTENT-TYPE"), "text/plain")
        self.assertEqual(list(response.iter_content(2)), [b"ab", b"cd", b"ef"])
        self.assertEqual(response.apparent_encoding, "utf-8")
        self.assertFalse(response.is_redirect)
        self.assertEqual(response.links, {})
        self.assertTrue(response)
        response.close()

    def test_response_redirect_links_and_common_request_methods(self):
        response = w.Response({
            "status": 301,
            "headers": {"Location": "https://example.invalid/next",
                         "Link": '<https://example.invalid/next>; rel="next"'},
            "body_base64": "",
        })
        self.assertTrue(response.is_redirect)
        self.assertTrue(response.is_permanent_redirect)
        self.assertEqual(response.links["next"]["url"], "https://example.invalid/next")
        self.assertEqual(response.history, ())
        self.assertIsNone(response.request)
        with self.assertRaises(w.UnsupportedSdk):
            w._get("https://fixture.invalid", stream="yes")

    def test_requests_basic_auth_is_encoded_in_host_headers(self):
        code = '''from base.spider import Spider as Base
import requests
class Spider(Base):
    def init(self, extend): pass
    def homeContent(self, filter):
        return requests.get("https://fixture.invalid", auth=("user", "pass")).status_code
'''
        output = run([configure(source(code=code)), call("init", []), call("home", [False])],
                     ["http"], lambda message: {"status": 200, "headers": {},
                                                "body_base64": ""})
        host = next(message for message in output if message["kind"] == "host")
        self.assertEqual(host["payload"]["headers"]["Authorization"], "Basic dXNlcjpwYXNz")


if __name__ == "__main__":
    unittest.main()
