"""Give every Khmer glyph a width of whole terminal columns.

Letters up to 1.6 columns wide are narrowed to one, wider ones fill two.
"""
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.pens.boundsPen import BoundsPen
CELL=588; SIDE=26
def cellfit(weights):
    """weights: (normal, for narrowed letters). Returns a 1000-upem Khmer font."""
    base=instantiateVariableFont(TTFont("dl/k.ttf"),{"wght":weights[0]}); heavy=instantiateVariableFont(TTFont("dl/k.ttf"),{"wght":weights[1]})
    gs,hs=base.getGlyphSet(),heavy.getGlyphSet(); cm=base.getBestCmap(); rep={}
    import copy;gs0=instantiateVariableFont(TTFont('dl/k.ttf'),{'wght':weights[0]}).getGlyphSet();new={};move={};bounds0={}
    YS=0.94
    def ink(s,n):
        p=BoundsPen(s);s[n].draw(p);return p.bounds
    for n in ('uni17C1','uni17C2','uni17C3',RO):bounds0[n]=ink(gs0,n)
    khm={n for n in base.getGlyphOrder() if n.startswith("uni17") or n.startswith("uni25CC")} | {n for u,n in cm.items() if 0x1780<=u<=0x17ff}
    for n in base.getGlyphOrder():
        if n not in khm: continue
        adv=base["hmtx"][n][0]; b=ink(gs,n)
        if not b: continue
        if adv<200:                      # marks: only made smaller
            a,c=0.80,0; s=gs; w=round(adv*a)
        else:
            cells=1 if adv<=960 else 2 if adv<=1560 else 3
            room=cells*CELL-2*SIDE; width=b[2]-b[0]
            a=room/width
            a=min(a,1.22)                # thin letters are not blown up
            s=hs if a<0.86 else gs
            if s is hs: b=ink(hs,n); a=min(room/(b[2]-b[0]),1.0)
            w=cells*CELL; c=(w-a*(b[2]-b[0]))/2-a*b[0]
            if n.startswith(RO): c=w-SIDE-a*b[2]; 
        rec=DecomposingRecordingPen(s);s[n].draw(rec);pen=TTGlyphPen(None);rec.replay(TransformPen(pen,(a,0,0,YS,c,0)));new[n]=(pen.glyph(),w);move[n]=(a,c)
    for n,(g,w) in new.items():
        base["glyf"][n]=g;g.recalcBounds(base["glyf"]);base["hmtx"][n]=(w,getattr(g,"xMin",0))
    seen=set()
    def anc(x,n):
        if x is None or id(x) in seen or n not in move:return
        seen.add(id(x));a,c=move[n];x.XCoordinate=round(a*x.XCoordinate+c);x.YCoordinate=round(YS*x.YCoordinate);x.Format=1
        for t in("XDeviceTable","YDeviceTable"):
            if hasattr(x,t):delattr(x,t)
    g=base["GPOS"].table
    for l in g.LookupList.Lookup:   # kerning would move letters out of their columns
        l.SubTable=[x for x in l.SubTable if type(getattr(x,"ExtSubTable",x)).__name__!="PairPos"];l.SubTableCount=len(l.SubTable)
    kinds=set()
    for lk in base["GPOS"].table.LookupList.Lookup:
        for st in lk.SubTable:
            st=getattr(st,"ExtSubTable",st);kinds.add(type(st).__name__)
            if type(st).__name__=="MarkBasePos":
                for n,r in zip(st.MarkCoverage.glyphs,st.MarkArray.MarkRecord):anc(r.MarkAnchor,n)
                for n,r in zip(st.BaseCoverage.glyphs,st.BaseArray.BaseRecord):[anc(x,n) for x in r.BaseAnchor]
            elif type(st).__name__=="MarkMarkPos":
                for n,r in zip(st.Mark1Coverage.glyphs,st.Mark1Array.MarkRecord):anc(r.MarkAnchor,n)
                for n,r in zip(st.Mark2Coverage.glyphs,st.Mark2Array.Mark2Record):[anc(x,n) for x in r.Mark2Anchor]
    # beside ro, a front vowel and ro share one column
    small={}
    for n,x in (("uni17C1",0),("uni17C2",0),("uni17C3",0),(RO,1)):
        rec=DecomposingRecordingPen(gs);gs0[n].draw(rec);pen=TTGlyphPen(None);b=bounds0[n];a=min(0.94,(CELL/2-14)/(b[2]-b[0]));rec.replay(TransformPen(pen,(a,0,0,YS,8-a*b[0],0)));small[n]=pen.glyph()
    base.setGlyphOrder(base.getGlyphOrder()+[n+".rkm" for n in small])
    for n,g in small.items():base["glyf"].glyphs[n+".rkm"]=g;base["hmtx"][n+".rkm"]=(CELL//2,8)
    return base
RO="uni17D2179A"
