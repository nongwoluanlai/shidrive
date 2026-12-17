# ShiDrive 语音服务：由使驾以「语音运行环境」里的 Python 启动，常驻内存（模型只加载一次）。
# 协议：stdin / stdout 每行一个 JSON。请求 {"id", "op", ...}；响应 {"id", "ok", ...} 或 {"id", "ok": false, "error"}。
# 父进程退出（stdin 关闭）后自动结束。不联网；只在工作目录写唤醒词列表（kws_keywords.txt）；日志写 stderr。
# 唤醒词检测（kws_*）由使驾另起一个单线程实例运行，不与识别 / 合成抢同一把锁。
import base64
from collections import OrderedDict
import json
import os
import re
import sys
import threading
import traceback

_OUT = sys.stdout
sys.stdout = sys.stderr  # 第三方库的 print 不得污染协议通道

_lock = threading.Lock()
_cache = OrderedDict()
_MAX_CACHE = 3


def _cache_get(key):
    if key in _cache:
        _cache.move_to_end(key)
        return _cache[key]
    return None


def _cache_put(key, val):
    _cache[key] = val
    _cache.move_to_end(key)
    while len(_cache) > _MAX_CACHE:
        old_key, _ = _cache.popitem(last=False)
        log("cache evicted", old_key)
    return val


def log(*a):
    print("[voice]", *a, file=sys.stderr, flush=True)


def threads():
    try:
        n = int(os.environ.get("SHIDRIVE_VOICE_THREADS", "0"))
    except ValueError:
        n = 0
    if n <= 0:
        n = max(1, min(4, (os.cpu_count() or 2) // 2))
    return n


def pcm16_b64(samples, rate):
    import numpy as np

    a = np.asarray(samples, dtype=np.float32)
    peak = float(np.abs(a).max()) if a.size else 0.0
    if peak > 1.0:
        a = a / peak
    b = (np.clip(a, -1.0, 1.0) * 32767.0).astype("<i2").tobytes()
    rate_i = max(1, int(rate or 16000))
    return {"rate": rate_i, "pcm": base64.b64encode(b).decode("ascii"), "seconds": round(a.size / float(rate_i), 3)}


def p(d, *names):
    return os.path.join(d, *names)


# ---------------------------------------------------------------- ASR (SenseVoice)

def asr_model(d):
    key = ("asr", d)
    cached = _cache_get(key)
    if cached is not None:
        return cached
    import sherpa_onnx

    model = p(d, "model.int8.onnx")
    if not os.path.exists(model):
        model = p(d, "model.onnx")
    m = sherpa_onnx.OfflineRecognizer.from_sense_voice(
        model=model, tokens=p(d, "tokens.txt"), use_itn=True, num_threads=threads(), language="auto"
    )
    log("asr loaded", d)
    return _cache_put(key, m)


def op_asr(req):
    import numpy as np

    rec = asr_model(req["dir"])
    raw = base64.b64decode(req["pcm"])
    if len(raw) & 1:
        raw = raw[:-1]
    a = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    s = rec.create_stream()
    s.accept_waveform(int(req.get("rate", 16000)), a)
    rec.decode_stream(s)
    text = re.sub(r"<\|[^|]*\|>", "", s.result.text or "").strip()
    return {"text": text, "lang": (getattr(s.result, "lang", "") or "").strip("<|>")}


# ---------------------------------------------------------------- TTS (sherpa-onnx：Melo / Kokoro)

def tts_sherpa(kind, d):
    key = ("tts", kind, d)
    cached = _cache_get(key)
    if cached is not None:
        return cached
    import sherpa_onnx

    fsts = ",".join(x for x in [p(d, n) for n in ("date.fst", "number.fst", "phone.fst", "date-zh.fst", "number-zh.fst", "phone-zh.fst")] if os.path.exists(x))
    if kind == "vits":  # sherpa-vits 语音包：文件名 / 参数来自 voice.json
        with open(p(d, "voice.json"), encoding="utf-8") as _f:
            meta = json.load(_f)
        rules = meta.get("rule_fsts")
        if not isinstance(rules, list):
            rules = [n for n in ("phone.fst", "date.fst", "number.fst", "new_heteronym.fst") if os.path.exists(p(d, n))]
        fsts = ",".join(p(d, n) for n in rules if isinstance(n, str) and os.path.exists(p(d, n)))
        dd = p(d, meta.get("dict") or "dict")

        def num(k, dv, lo, hi):
            try:
                return max(lo, min(hi, float(meta.get(k, dv))))
            except (TypeError, ValueError):
                return dv

        mc = sherpa_onnx.OfflineTtsModelConfig(
            vits=sherpa_onnx.OfflineTtsVitsModelConfig(
                model=p(d, meta.get("model") or "model.onnx"), lexicon=p(d, meta.get("lexicon") or "lexicon.txt"),
                tokens=p(d, meta.get("tokens") or "tokens.txt"), dict_dir=dd if os.path.isdir(dd) else "",
                noise_scale=num("noise_scale", 0.667, 0.0, 1.5), noise_scale_w=num("noise_scale_w", 0.8, 0.0, 1.5),
            ),
            num_threads=threads(),
        )
    elif kind == "kokoro":
        model = p(d, "model.int8.onnx") if os.path.exists(p(d, "model.int8.onnx")) else p(d, "model.onnx")
        lex = ",".join(x for x in [p(d, "lexicon-us-en.txt"), p(d, "lexicon-zh.txt")] if os.path.exists(x))
        mc = sherpa_onnx.OfflineTtsModelConfig(
            kokoro=sherpa_onnx.OfflineTtsKokoroModelConfig(
                model=model, voices=p(d, "voices.bin"), tokens=p(d, "tokens.txt"),
                data_dir=p(d, "espeak-ng-data"), dict_dir=p(d, "dict"), lexicon=lex,
            ),
            num_threads=threads(),
        )
    else:
        mc = sherpa_onnx.OfflineTtsModelConfig(
            vits=sherpa_onnx.OfflineTtsVitsModelConfig(
                model=p(d, "model.onnx"), lexicon=p(d, "lexicon.txt"), tokens=p(d, "tokens.txt"), dict_dir=p(d, "dict"),
            ),
            num_threads=threads(),
        )
    cfg = sherpa_onnx.OfflineTtsConfig(model=mc, rule_fsts=fsts, max_num_sentences=1)
    m = sherpa_onnx.OfflineTts(cfg)
    log("tts loaded", kind, d)
    return _cache_put(key, m)


# ---------------------------------------------------------------- TTS (角色语音包：ESPnet VITS → ONNX，日语 pyopenjtalk)

_JA_KEEP = re.compile(r"[^\u3040-\u30ff\u3400-\u9fff\uf900-\ufaff\uff10-\uff19\uff21-\uff3a\uff41-\uff5a0-9A-Za-z、。！？!?,.，…ー～〜「」『』（）()\s]")


def g2p_accent_with_pause(text):
    import pyopenjtalk

    try:
        labels = pyopenjtalk.extract_fullcontext(text)
    except Exception:  # 个别读音修正需要额外词典时退回原版 OpenJTalk
        labels = pyopenjtalk.extract_fullcontext(text, use_vanilla=True)
    phones = []
    for lab in labels:
        if lab.split("-")[1].split("+")[0] == "pau":
            phones.append("pau")
            continue
        m = re.findall(r"\-(.*?)\+.*?\/A:([0-9\-]+).*?\/F:.*?_([0-9]+)", lab)
        if len(m) == 1:
            phones += [m[0][0], m[0][2], m[0][1]]
    return phones


def pack(d):
    key = ("pack", d)
    cached = _cache_get(key)
    if cached is not None:
        return cached
    import onnxruntime as ort

    with open(p(d, "voice.json"), encoding="utf-8") as _f:
        meta = json.load(_f)
    tok = meta.get("tokens", "tokens.json")
    with open(p(d, tok), encoding="utf-8") as _f:
        if tok.endswith(".json"):
            tokens = json.load(_f)
        else:
            tokens = [l.rstrip("\n").split(" ")[0] for l in _f]
    so = ort.SessionOptions()
    so.intra_op_num_threads = threads()
    sess = ort.InferenceSession(p(d, meta.get("model", "model.onnx")), sess_options=so, providers=["CPUExecutionProvider"])
    log("voice pack loaded", d)
    return _cache_put(key, (meta, {t: i for i, t in enumerate(tokens)}, sess))


def tts_pack(d, text, speed):
    import numpy as np

    meta, idx, sess = pack(d)
    if meta.get("engine") != "espnet-vits-onnx":
        raise RuntimeError("不支持的语音包引擎：%s" % meta.get("engine"))
    try:
        import jaconv

        text = jaconv.normalize(text)
    except Exception:
        pass
    text = _JA_KEEP.sub("", text).strip()
    if not text:
        return pcm16_b64([], meta.get("sample_rate", 22050))
    unk = idx.get("<unk>", 1)
    ids = [idx.get(ph, unk) for ph in g2p_accent_with_pause(text)]
    if not ids:
        return pcm16_b64([], meta.get("sample_rate", 22050))
    x = np.array([ids], dtype=np.int64)
    feeds = {
        "text": x,
        "text_lengths": np.array([x.shape[1]], dtype=np.int64),
        "noise_scale": np.array(float(meta.get("noise_scale", 0.667)), dtype=np.float32),
        "noise_scale_dur": np.array(float(meta.get("noise_scale_dur", 0.8)), dtype=np.float32),
        "alpha": np.array(1.0 / max(0.5, min(2.0, float(speed or 1.0))), dtype=np.float32),
    }
    wav = sess.run(None, feeds)[0].reshape(-1)
    return pcm16_b64(wav, meta.get("sample_rate", 22050))


# 英文缩写：Kokoro / Melo 会把整串大写（API、JSON）当成未登录词直接跳过，拆成单个字母才读；
# 中文 VITS 语音包只有汉字词典，英文一律跳过：缩写和 3 个字母以内的短词改成中文字母读法
_ACRONYM = re.compile(r"(?<![A-Za-z])[A-Z]{2,6}(?![A-Za-z])")
_SHORT_EN = re.compile(r"(?<![A-Za-z])[A-Za-z]{1,3}(?![A-Za-z])")
_ZH_LETTERS = dict(zip("ABCDEFGHIJKLMNOPQRSTUVWXYZ", [
    "诶", "必", "西", "迪", "伊", "艾弗", "吉", "艾尺", "爱", "杰", "开", "艾勒", "艾姆",
    "恩", "欧", "批", "扣", "阿", "艾斯", "替", "优", "维", "达布溜", "艾克斯", "歪", "贼"]))
_END_PUNCT = "。！？!?.…~～，,、；;：:」』）)\"'”’"


def speech_text(kind, text):
    """合成前整理文本：英文缩写改成读得出来的形式；句末没有标点时补「。」（VITS 遇到没有句末标点的结尾容易把最后一个字吞掉）"""
    text = (text or "").strip()
    if not text:
        return text
    if kind in ("kokoro", "melo"):
        text = _ACRONYM.sub(lambda m: " " + " ".join(m.group(0).lower()) + " ", text)
    elif kind == "vits":
        spell = lambda m: "".join(_ZH_LETTERS.get(c, "") for c in m.group(0).upper())
        text = _SHORT_EN.sub(spell, _ACRONYM.sub(spell, text))
    text = re.sub(r"\s{2,}", " ", text).strip()
    if text and text[-1] not in _END_PUNCT:
        text += "。"
    return text


def tts_preset(req, d, text, speed):
    """预设音色语音包：底模（kokoro/melo/vits 语音包）的某个说话人 + 变调。
    变调不做 DSP：先按 1/f 放慢合成，再把采样率标成 rate*f 播放——音高升 f 倍、时长复原。"""
    base = req.get("base", "")
    if base not in ("melo", "kokoro", "vits"):
        raise RuntimeError("未知的底模：%s" % base)
    tts = tts_sherpa(base, d)
    text = speech_text(base, text)
    if not text:
        return pcm16_b64([], tts.sample_rate)
    pitch = max(-8.0, min(8.0, float(req.get("pitch") or 0.0)))
    f = 2.0 ** (pitch / 12.0)
    sid = int(req.get("sid") or 0)
    if sid < 0 or sid >= max(1, tts.num_speakers):
        sid = 0
    audio = tts.generate(text, sid=sid, speed=max(0.3, min(2.5, speed / f)))
    return pcm16_b64(audio.samples, int(round(audio.sample_rate * f)))


def op_tts(req):
    engine = req.get("engine", "")
    d = req["dir"]
    text = (req.get("text") or "").strip()
    speed = float(req.get("speed") or 1.0)
    if engine == "pack":
        return tts_pack(d, text, speed)
    if engine == "preset":
        return tts_preset(req, d, text, speed)
    if engine not in ("melo", "kokoro"):
        raise RuntimeError("未知的语音引擎：%s" % engine)
    tts = tts_sherpa(engine, d)
    text = speech_text(engine, text)
    if not text:
        return pcm16_b64([], tts.sample_rate)
    sid = int(req.get("sid") or 0)
    if sid < 0 or sid >= max(1, tts.num_speakers):
        sid = 0
    audio = tts.generate(text, sid=sid, speed=speed)
    return pcm16_b64(audio.samples, audio.sample_rate)


# ---------------------------------------------------------------- 唤醒词（sherpa-onnx KeywordSpotter，GigaSpeech 英文 zipformer）

def _varint(b, i):
    r = s = 0
    while True:
        c = b[i]
        i += 1
        r |= (c & 0x7F) << s
        s += 7
        if c < 0x80:
            return r, i


def spm_vocab(path):
    """读 sentencepiece 的 bpe.model（protobuf）：pieces = 字段 1（piece = 1，score = 2，type = 3）。不依赖 sentencepiece 包。"""
    key = ("spm", path)
    if key in _cache:
        return _cache[key]
    import struct

    b = open(path, "rb").read()
    i = 0
    vocab = {}
    while i < len(b):
        k, i = _varint(b, i)
        f, t = k >> 3, k & 7
        if t == 0:
            _, i = _varint(b, i)
            continue
        if t == 1:
            i += 8
            continue
        if t == 5:
            i += 4
            continue
        n, i = _varint(b, i)
        chunk = b[i:i + n]
        i += n
        if f != 1:
            continue
        j = 0
        piece, score, typ = None, 0.0, 1
        while j < len(chunk):
            kk, j = _varint(chunk, j)
            ff, tt = kk >> 3, kk & 7
            if tt == 2:
                m, j = _varint(chunk, j)
                if ff == 1:
                    piece = chunk[j:j + m].decode("utf-8", "replace")
                j += m
            elif tt == 5:
                if ff == 2:
                    score = struct.unpack("<f", chunk[j:j + 4])[0]
                j += 4
            elif tt == 0:
                v, j = _varint(chunk, j)
                if ff == 3:
                    typ = v
            elif tt == 1:
                j += 8
        if piece is not None and typ in (1, 4):
            vocab[piece] = score
    _cache[key] = vocab
    return vocab


def spm_encode(text, vocab):
    """unigram 分词（Viterbi，取得分最高的切分）；词首带 ▁，与 icefall 训练时一致（全大写）。"""
    out = []
    maxlen = max((len(x) for x in vocab), default=1)
    for w in text.upper().split():
        word = "\u2581" + w
        n = len(word)
        best = [(-1e18, -1)] * (n + 1)
        best[0] = (0.0, -1)
        for e in range(1, n + 1):
            for s in range(max(0, e - maxlen), e):
                sc = vocab.get(word[s:e])
                if sc is None:
                    if e - s != 1:
                        continue
                    sc = -100.0
                if best[s][0] + sc > best[e][0]:
                    best[e] = (best[s][0] + sc, s)
        seg = []
        e = n
        while e > 0:
            s = best[e][1]
            seg.append(word[s:e])
            e = s
        out += seg[::-1]
    return out


def find_onnx(d, part):
    names = sorted(x for x in os.listdir(d) if x.startswith(part) and x.endswith(".onnx"))
    int8 = [x for x in names if x.endswith(".int8.onnx")]
    if not names:
        raise RuntimeError("唤醒词模型缺少 %s*.onnx" % part)
    return p(d, (int8 or names)[0])


_kws = {"key": None, "spotter": None, "stream": None, "names": {}}


def kws_setup(req):
    d = req["dir"]
    words = [w.strip() for w in req.get("keywords") or [] if w and w.strip()]
    if not words:
        raise RuntimeError("没有设置唤醒词")
    th = float(req.get("threshold") or 0.25)
    boost = float(req.get("boost") or 1.5)
    key = json.dumps([d, words, th, boost])
    if _kws["key"] == key:
        return []
    import sherpa_onnx

    vocab = spm_vocab(p(d, "bpe.model"))
    with open(p(d, "tokens.txt"), encoding="utf-8") as _f:
        known = set(l.split(" ")[0] for l in _f if l.strip())
    lines, names, shown = [], {}, []
    for w in words:
        toks = spm_encode(w, vocab)
        bad = [t for t in toks if t not in known]
        if not toks or bad:
            raise RuntimeError("唤醒词无法识别（只支持英文字母）：%s" % w)
        tag = re.sub(r"[^A-Z0-9]+", "_", w.upper()).strip("_") or "WAKE"
        names[tag] = w
        lines.append("%s :%s #%s @%s" % (" ".join(toks), boost, th, tag))
        shown.append(" ".join(toks))
    kf = os.path.abspath("kws_keywords.txt")
    with open(kf, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
    spotter = sherpa_onnx.KeywordSpotter(
        tokens=p(d, "tokens.txt"), encoder=find_onnx(d, "encoder"), decoder=find_onnx(d, "decoder"), joiner=find_onnx(d, "joiner"),
        keywords_file=kf, num_threads=threads(), max_active_paths=4, num_trailing_blanks=1,
        keywords_score=boost, keywords_threshold=th, provider="cpu",
    )
    _kws.update(key=key, spotter=spotter, stream=spotter.create_stream(), names=names)
    log("kws ready", words, shown)
    return shown


def op_kws_feed(req):
    import numpy as np

    shown = kws_setup(req)
    k, st = _kws["spotter"], _kws["stream"]
    raw = base64.b64decode(req.get("pcm") or "")
    if len(raw) & 1:
        raw = raw[:-1]
    a = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    hits = []
    if a.size:
        st.accept_waveform(int(req.get("rate", 16000)), a)
        while k.is_ready(st):
            k.decode_stream(st)
            r = k.get_result(st)
            if r:
                hits.append(_kws["names"].get(r, r))
                k.reset_stream(st)
    out = {"hits": hits}
    if shown:
        out["tokens"] = shown
    return out


def op_kws_reset(_req):
    if _kws["spotter"] is not None:
        _kws["stream"] = _kws["spotter"].create_stream()
    return {}


def op_ping(_req):
    out = {"python": sys.version.split()[0]}
    for mod in ("numpy", "onnxruntime", "sherpa_onnx", "pyopenjtalk"):
        try:
            m = __import__(mod)
            out[mod] = getattr(m, "__version__", "ok")
        except Exception as e:  # 报告缺失的组件
            out[mod] = "ERROR: %s" % e
    return out


def op_unload(_req):
    _cache.clear()
    _kws.update(key=None, spotter=None, stream=None, names={})
    return {}


OPS = {"ping": op_ping, "asr": op_asr, "tts": op_tts, "unload": op_unload, "kws_feed": op_kws_feed, "kws_reset": op_kws_reset}


def reply(obj):
    _OUT.write(json.dumps(obj, ensure_ascii=False) + "\n")
    _OUT.flush()


def main():
    log("ready", sys.version.split()[0], "threads", threads())
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        rid = None
        try:
            req = json.loads(line)
            rid = req.get("id")
            fn = OPS.get(req.get("op"))
            if fn is None:
                raise RuntimeError("unknown op")
            with _lock:
                res = fn(req)
            res["id"] = rid
            res["ok"] = True
            reply(res)
        except Exception as e:
            log(traceback.format_exc())
            reply({"id": rid, "ok": False, "error": "%s: %s" % (type(e).__name__, e)})


if __name__ == "__main__":
    main()
