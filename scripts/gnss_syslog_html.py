"""Data-driven last-session version of the GNSS syslog HTML report."""
from pathlib import Path
import base64
from collections import Counter
import hashlib
import html
import io
import json
import re
import statistics


def render(source, output):
    import matplotlib
    matplotlib.use('Agg')
    import matplotlib.pyplot as plt
    import numpy as np
    source, output = Path(source), Path(output)
    output.mkdir(parents=True, exist_ok=True)
    data = source.read_bytes()
    (output/'syslog-full.txt').write_bytes(data)
    lines = data.decode('utf-8', errors='replace').splitlines(keepends=True)
    starts, previous = [], -1
    for i, line in enumerate(lines):
        m = re.match(r'(\d+)\s+([\d.]+)\s+(INFO|WARN|ERROR|DEBUG)\s+(\S+)\s+(.*)', line)
        if m:
            seq = int(m[1])
            if not starts or seq <= previous:
                starts.append(i)
            previous = seq
    if not starts:
        raise ValueError('No syslog sessions found')
    start = starts[-1]
    selected = ''.join(lines[start:])
    (output/'syslog.txt').write_bytes(selected.encode('utf-8'))
    rows = []
    for i, line in enumerate(lines[start:], start+1):
        if not line.endswith('\n'):
            continue
        m = re.match(r'(\d+)\s+([\d.]+)\s+(INFO|WARN|ERROR|DEBUG)\s+(\S+)\s+(.*)', line)
        if m:
            rows.append(dict(line=i,t=float(m[2]),msg=m[5],f=dict(re.findall(r'(\w+)=(\S+)',m[5]))))
    def pick(tag, src=None):
        return [r for r in (rows if src is None else src) if r['msg'].startswith(tag)]
    def num(r,k):
        v=r['f'].get(k,'')
        if v.startswith('Some('): v=v[5:-1]
        try: return float(v)
        except ValueError: return None
    def stats(src,k):
        a=[num(r,k) for r in src if num(r,k) is not None]
        return dict(n=len(a),min=min(a),median=statistics.median(a),max=max(a)) if a else None
    times, pps, gps = pick('time accepted='), pick('gps_pps '), pick('gps state=')
    rf, span, spectra = pick('GNSS DIAG MON-RF '), pick('GNSS DIAG MON-SPAN '), pick('GNSS DIAG SPAN32 ')
    sat, sig, raw = pick('GNSS DIAG NAV-SAT '), pick('GNSS DIAG NAV-SIG '), pick('gps_time week=')
    power=pick('GNSS power=')
    windows=[dict(name='Initial tracking',start=0,end=rows[-1]['t'])]
    for r in power:
        if r['f']['power']=='off': windows[-1]['end']=r['t']
        elif r['f']['power']=='on': windows.append(dict(name=f'Wake {len(windows)}',start=r['t'],end=rows[-1]['t']))
    def within(src,w): return [r for r in src if w['start']<=r['t']<=w['end']]
    summary=dict(source=str(source),full_sha256=hashlib.sha256(data).hexdigest(),session_count=len(starts),
                 first_source_line=start+1,last_complete_source_line=rows[-1]['line'],duration_s=rows[-1]['t'],
                 trailing_partial=not data.endswith(b'\n'),windows=[],final_time=times[-1] if times else None)
    for w in windows:
        tr=within(times,w)
        after=next((r for r in times if r['t']>=w['end']),tr[-1] if tr else None)
        before=next((r for r in reversed(times) if r['t']<w['start']),None)
        wr=dict(**w,pps=len(within(pps,w)),gps_flags=dict(Counter(r['f']['gps_valid'] for r in within(pps,w))),
            accepted_delta=int(num(after,'accepted')-(num(before,'accepted') if before else 0)) if after else None,
            rejected_delta=int(num(after,'rejected')-(num(before,'rejected') if before else 0)) if after else None,
            rf={k:stats(within(rf,w),k) for k in ['noise','agc','cw']},pga=stats(within(span,w),'pga_db'),
            satellites={k:stats(within(sat,w),k) for k in ['count','signals','used','max_cno']},
            receiver_accuracy_ns=stats([r for r in within(raw,w) if int(r['f']['valid'],16)&3==3],'tacc_ns'),
            final_health=after)
        summary['windows'].append(wr)
    (output/'summary.json').write_text(json.dumps(summary,indent=2)+'\n',encoding='utf-8')
    colors=['#087f75','#b66a00','#b4394c','#6250a4']
    plt.rcParams.update({'font.size':10,'axes.spines.top':False,'axes.spines.right':False,'svg.fonttype':'none'})
    figures=[]
    def save(fig,name,caption):
        fig.savefig(output/(name+'.png'),dpi=140,bbox_inches='tight')
        b=io.StringIO(); fig.savefig(b,format='svg',bbox_inches='tight');plt.close(fig)
        svg=b.getvalue();svg=svg[svg.index('<svg'):]
        figures.append(f'<figure>{svg}<figcaption>{html.escape(caption)}</figcaption></figure>')
    def line(ax,src,k,label,scale=1,**kw):
        src=[r for r in src if num(r,k) is not None]
        ax.plot([r['t']/60 for r in src],[num(r,k)*scale for r in src],label=label,**kw)
    def axes_style(ax):
        ax.grid(alpha=.18);ax.set_xlabel('MCU uptime (minutes)')
        for i,w in enumerate(windows): ax.axvspan(w['start']/60,w['end']/60,color=colors[i%4],alpha=.06)
    fig,aa=plt.subplots(3,1,figsize=(11,8),layout='constrained',sharex=True)
    for k in ['accepted','rejected']: line(aa[0],times,k,k,drawstyle='steps-post')
    aa[0].set_ylabel('Time anchors');aa[0].legend()
    for i,w in enumerate(windows):
        pr=within(pps,w);aa[1].scatter([r['t']/60 for r in pr],[int(r['f']['gps_valid'],16) for r in pr],s=5,label=w['name'],color=colors[i%4])
    aa[1].set_yticks([0,1,3,7],['00','01','03','07']);aa[1].set_ylabel('Latest GPS validity');aa[1].legend()
    line(aa[2],times,'uncertainty','Host uncertainty',.001);aa[2].set_ylabel('Uncertainty (ms)')
    for ax in aa: axes_style(ax)
    save(fig,'01-overview','Accepted/rejected counters are cumulative. GPS flags are the latest TIMEGPS flags sampled at each raw edge; they do not certify pulse phase lock. Shaded regions are GPS-on windows.')
    fig,aa=plt.subplots(4,1,figsize=(11,10),layout='constrained',sharex=True)
    for i,w in enumerate(windows):
        for ax,src,k in zip(aa,[span,rf,rf,rf],['pga_db','agc','noise','cw']):
            line(ax,within(src,w),k,w['name'],color=colors[i%4],marker='.',ms=3)
    for ax,label in zip(aa,['PGA (dB)','AGC (raw counts)','Noise (raw units)','CW suppression (0–255)']): ax.set_ylabel(label);axes_style(ax)
    aa[0].legend()
    for r in pick('audio_capture_started'):
        for ax in aa: ax.axvline(r['t']/60,color='#111',ls=':',alpha=.6)
    save(fig,'02-rf','SPAN/PGA and MON-RF AGC/noise/CW throughout the session. Dotted vertical lines mark audio capture start. No interpolation crosses GPS-off periods. Gain and noise indicators alone cannot identify an interference source.')
    fig,aa=plt.subplots(2,1,figsize=(11,6),layout='constrained',sharex=True)
    line(aa[0],times,'ppb','Frequency correction',.001);aa[0].set_ylabel('Correction (ppm)')
    line(aa[1],times,'residual','Last evaluated residual',.001);aa[1].set_ylabel('Residual (ms)')
    for ax in aa:axes_style(ax)
    save(fig,'03-time','Residual is the last evaluated value, which can remain stale during holdover or cadence-gate rejection. It must not be interpreted as a fresh residual at every health record. Frequency lock can remain true after GPS loss.')
    fig,aa=plt.subplots(2,1,figsize=(11,6),layout='constrained',sharex=True)
    for k in ['count','signals','used']:line(aa[0],sat,k,k,marker='.',ms=3)
    line(aa[1],sig,'max_cno','Max C/N0',marker='.',ms=3)
    aa[0].legend();aa[0].set_ylabel('NAV-SAT entries');aa[1].set_ylabel('C/N₀ (dB-Hz)')
    for ax in aa:axes_style(ax)
    save(fig,'04-satellites','Listed SV entries are distinct from positive-C/N₀ signals and signals used in a solution. Detailed diagnostics can end after calibrated anchor acquisition; missing samples are not zero reception.')
    fig,aa=plt.subplots(2,1,figsize=(11,6),layout='constrained',sharex=True)
    for i,w in enumerate(windows):
        pr=[r for r in within(pps,w) if num(r,'delta_us') is not None and 990000<num(r,'delta_us')<1010000]
        aa[0].scatter([r['t']/60 for r in pr],[num(r,'delta_us')-1e6 for r in pr],s=5,color=colors[i%4],label=w['name'])
        line(aa[1],within(pps,w),'irq_age_us',w['name'],color=colors[i%4])
    aa[0].set_ylabel('PPS interval − 1 s (µs)');aa[1].set_ylabel('IRQ age (µs)');aa[0].legend()
    for ax in aa:axes_style(ax)
    save(fig,'05-pps','Steady PPS intervals exclude power/reset transients outside 0.99–1.01 seconds. Hardware capture timing is separate from log-write time; a steady cadence alone does not establish absolute phase.')
    fig,ax=plt.subplots(figsize=(11,4),layout='constrained')
    for i,w in enumerate(windows):
        sr=within(spectra,w)
        if sr:
            a=np.array([list(bytes.fromhex(r['f']['max8_qdb_hex'])) for r in sr])/4
            x=(1566500000+32000000*(np.arange(32)*8+3.5-127)/256)/1e6
            ax.plot(x,np.median(a,axis=0),label=f"{w['name']} (n={len(sr)})",color=colors[i%4])
            ax.fill_between(x,a.min(axis=0),a.max(axis=0),alpha=.12,color=colors[i%4])
    ax.set_xlabel('Frequency (MHz)');ax.set_ylabel('SPAN relative dB');ax.grid(alpha=.18);ax.legend()
    save(fig,'06-spectrum','Median spectrum group maxima and min–max envelope. Each group spans eight 125 kHz bins. Values are comparative, not calibrated dBm, and PGA is logged separately.')
    esc=html.escape
    def fmt(s):
        if not s:return 'Unavailable'
        return f"{s['min']:g}–{s['max']:g} (median {s['median']:g}; n={s['n']})"
    headers=['GPS-on window','Accepted Δ','Rejected Δ','Raw PPS / flags','PGA dB','AGC','Noise','Max C/N₀']
    table='<table><tr>'+''.join('<th>'+h+'</th>' for h in headers)+'</tr>'
    for w in summary['windows']:
        cells=[f"{w['name']} · {w['start']:.3f}–{w['end']:.3f} s",w['accepted_delta'],w['rejected_delta'],f"{w['pps']} / {w['gps_flags']}",fmt(w['pga']),fmt(w['rf']['agc']),fmt(w['rf']['noise']),fmt(w['satellites']['max_cno'])]
        table+='<tr>'+''.join('<td>'+esc(str(c))+'</td>' for c in cells)+'</tr>'
    table+='</table>'
    events=[r for r in rows if any(r['msg'].startswith(t) for t in ['startup app=','audio_capture_started','GNSS power=','GNSS DIAG disabled','GNSS CFG-RST','gps_time week=','gps_time_join '])]
    audit='\n'.join(f"L{r['line']} · {r['t']:.3f}s · {r['msg']}" for r in events)
    css='body{font:16px/1.6 system-ui,sans-serif;color:#16313b;background:#edf2f2;margin:0}main{max-width:1180px;margin:auto;background:white;padding:40px}h1{font-size:36px}figure{margin:30px 0;border:1px solid #d5e0e1;padding:12px}svg{width:100%;height:auto}svg text{font-family:Arial,sans-serif!important}figcaption{font-size:13px;color:#526772}table{border-collapse:collapse;width:100%;font-size:13px}td,th{border:1px solid #d5e0e1;padding:10px;text-align:left}th{background:#eaf2ef}pre{white-space:pre-wrap;font-size:12px;overflow-wrap:anywhere}code{overflow-wrap:anywhere}.wrap{overflow:auto}a{color:#087f75}'
    final=times[-1]['f'] if times else {}
    result=f'''<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>L4 GNSS — last syslog session</title><style>{css}</style><main>
<h1>L4 GNSS: last session in the updated syslog</h1>
<p>14 December 2026 · Session {len(starts)} of {len(starts)} · source lines {start+1}–{rows[-1]['line']} · {rows[-1]['t']:.3f} seconds uptime. Earlier boots are excluded. The previous report is preserved.</p>
<p>Final counters: <strong>{esc(final.get('accepted','?'))} accepted, {esc(final.get('rejected','?'))} rejected</strong>; calibration locked={esc(final.get('locked','?'))}, correction={float(final.get('ppb',0))/1000:g} ppm. Counter deltas below include the first health sample after power-off where available.</p>
<div class="wrap">{table}</div>
<p>This run retains RF diagnostics during initial calibration. Compare the RF traces around audio capture start and before/after GPS sleep. These measurements can show correlation with recording; they do not identify the physical interference source by themselves.</p>
{''.join(figures)}
<h2>Source and caveats</h2><p>All time axes are MCU uptime. A truncated final record is excluded from calculations. Raw PPS validity is the latest received GPS time flag, not a pulse-lock indicator. No audio files were checked and no card contents were changed.</p>
<p>Full source SHA-256: <code>{summary['full_sha256']}</code>. <a href="syslog-full.txt">Full preserved log</a> · <a href="syslog.txt">Last-session log</a> · <a href="summary.json">Machine-readable summary</a>.</p>
<details><summary>GPS chronology (original source line numbers)</summary><pre>{esc(audit)}</pre></details>
<script id="original-log" type="application/octet-stream">{base64.b64encode(data).decode()}</script>
</main></html>'''
    (output/'report.html').write_text(result,encoding='utf-8')
    assert result.count('<svg')==6
    print(json.dumps(summary,indent=2))
    print('HTML:',(output/'report.html').resolve())
