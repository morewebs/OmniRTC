# Recorded speech for the calls, and what became of it.
#   speech.py make <out.wav> <in.wav>...            join sentences with short pauses
#   speech.py score <job.json>                      ViSQOL (speech mode) of what was heard
#   speech.py selfcheck <speech.wav>                the score on known input
# ViSQOL: Google's full-reference measure of speech quality, here through visqol-python
# (Apache-2.0), with the lattice mapping the C++ program uses by default. 1 is worst.
import json, sys
import numpy as np
import soundfile as sf
from scipy.signal import fftconvolve, resample_poly

RATE = 16000
SEGMENT_S = 10
MAX_LAG_S = 8

def make(out, inputs):
    parts, rate = [], None
    for path in inputs:
        data, r = sf.read(path, dtype='float32')
        assert rate in (None, r)
        rate = r
        parts += [data, np.zeros(int(0.3 * r), dtype='float32')]
    sf.write(out, np.concatenate(parts), rate, subtype='PCM_16')

def to16k(x, rate):
    g = np.gcd(int(rate), RATE)
    return resample_poly(x, RATE // g, int(rate) // g) if rate != RATE else x

def envelope(x):
    n = len(x) // 16  # 1 ms
    e = np.sqrt(np.mean(x[:n * 16].reshape(n, 16) ** 2, axis=1))
    return e - e.mean()

def lag(ref, deg):
    """Seconds by which `deg` (starting with `ref`, and MAX_LAG_S longer) is late."""
    a, b = envelope(ref), envelope(deg)
    c = fftconvolve(b, a[::-1], mode='valid')
    # per unit of energy under the window, so a loud stretch does not win by being loud
    energy = fftconvolve(b ** 2, np.ones(len(a)), mode='valid')
    return int(np.argmax(c / np.sqrt(np.maximum(energy, 1e-9)))) / 1000

_api = None
def visqol(ref, deg):
    global _api
    if _api is None:
        from visqol import VisqolApi
        _api = VisqolApi()
        _api.create(mode='speech')
    return float(_api.measure_from_arrays(ref, deg, sample_rate=RATE).moslqo)

def score(speech, rec, rec_start, sent_at, frm, to):
    """`rec` (16 kHz) begins at wall time rec_start; slot 0 of the looped `speech` left at sent_at."""
    scores, lags = [], []
    at = frm
    while at + SEGMENT_S * 1000 <= to + 1:
        first = int((at - sent_at) / 1000 * RATE)
        ref = speech[np.arange(first, first + SEGMENT_S * RATE) % len(speech)]
        begin = int((at - rec_start) / 1000 * RATE)
        take = (SEGMENT_S + MAX_LAG_S) * RATE
        deg = np.zeros(take)
        lo, hi = max(0, begin), min(len(rec), begin + take)
        if hi > lo:
            deg[lo - begin:hi - begin] = rec[lo:hi]
        if np.sqrt(np.mean(deg ** 2)) < 1e-4:
            scores.append(1.0)
        else:
            late = lag(ref, deg)
            start = int(late * RATE)
            scores.append(visqol(ref, deg[start:start + SEGMENT_S * RATE]))
            lags.append(late * 1000)
        at += SEGMENT_S * 1000
    return {'speech_mos': float(np.mean(scores)) if scores else None,
            'speech_delay_ms': float(np.median(lags)) if lags else None,
            'speech_mos_segments': [round(s, 3) for s in scores]}

def selfcheck(path):
    speech, rate = sf.read(path)
    speech = to16k(speech, rate)
    loop = np.tile(speech, 3)
    run = lambda rec: score(speech, rec, rec_start=1000, sent_at=1000, frm=3000, to=33000)
    late = np.concatenate([np.zeros(int(0.25 * RATE)), loop])
    same = run(late)
    rng = np.random.default_rng(1)
    holes = late.copy()
    for start in range(0, len(holes) - 320, 320):
        if rng.random() < 0.3:
            holes[start:start + 320] = 0
    lossy = run(holes)
    silent = run(np.zeros_like(loop))
    other = run(late[7 * RATE:])
    print('selfcheck same', same['speech_mos'], 'lag', same['speech_delay_ms'], 'holes30', lossy['speech_mos'],
          'silent', silent['speech_mos'], 'other words', other['speech_mos'])
    assert same['speech_mos'] > 4.0 and abs(same['speech_delay_ms'] - 250) <= 5
    assert lossy['speech_mos'] < same['speech_mos'] - 1
    assert silent['speech_mos'] == 1.0
    assert other['speech_mos'] < 2.5

if __name__ == '__main__':
    what = sys.argv[1]
    if what == 'make':
        make(sys.argv[2], sys.argv[3:])
    elif what == 'selfcheck':
        selfcheck(sys.argv[2])
    else:
        job = json.load(open(sys.argv[2]))
        speech, rate = sf.read(job['speech'])
        rec = np.fromfile(job['pcm'], dtype='<i2').astype('float64') / 32768
        print(json.dumps(score(to16k(speech, rate), to16k(rec, job['rate']), job['rec_start'], job['sent_at'], job['from'], job['to'])))
