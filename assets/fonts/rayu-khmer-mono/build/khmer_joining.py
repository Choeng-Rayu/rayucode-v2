"""Make the joined Khmer glyphs land in terminal columns the way Rayu expects."""
import sys
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables import otTables as ot
from fontTools.otlLib import builder as B
from fontTools.pens.ttGlyphPen import TTGlyphPen
RO=["uni17D2179A"]   # ro written below another letter
AA="nospace"         # what is left of the vowel aa after it fused with its letter
def fix(p):
    f=TTFont(p);g=f["GSUB"].table;cm=f.getBestCmap();order=f.getGlyphOrder()
    def blank(name,adv):
        f["glyf"][name]=TTGlyphPen(None).glyph();f["hmtx"][name]=(adv,0)
        if "gvar" in f:del f["gvar"]
    blank("rkm.narrow",4);blank("rkm.none",0)
    f.setGlyphOrder(f.getGlyphOrder());gm=f.getReverseGlyphMap(rebuild=True)
    dc=cm[0x25cc]; sp=[cm[0x20],cm[0xa0],cm[0x17d9]]   # what Rayu puts ro on; a Khmer sign keeps it out of Latin text
    ro=[n for n in order if n in RO]; assert ro,RO
    n=len(g.LookupList.Lookup); L=[]
    def add(l):L.append(l);return n+len(L)-1
    def lk(t,sts):
        l=ot.Lookup();l.LookupType=t;l.LookupFlag=0;l.SubTable=sts;l.SubTableCount=len(sts);return l
    sub=lambda m:B.buildSingleSubstSubtable(m)
    a=add(lk(1,[sub({s:"rkm.narrow" for s in sp})])); b=add(lk(1,[sub({dc:"rkm.none"})]))
    def chain(back,inp,look,at,idx):
        s=ot.ChainContextSubst();s.Format=3
        cov=lambda x:B.buildCoverage(x,gm)
        s.BacktrackCoverage=[cov(x) for x in reversed(back)];s.InputCoverage=[cov(x) for x in inp];s.LookAheadCoverage=[cov(x) for x in look]
        s.BacktrackGlyphCount=len(back);s.InputGlyphCount=len(inp);s.LookAheadGlyphCount=len(look)
        r=ot.SubstLookupRecord();r.SequenceIndex=at;r.LookupListIndex=idx;s.SubstLookupRecord=[r];s.SubstCount=1;return s
    top=[add(lk(6,[chain([],[sp],[ro,[dc]],0,a)])), add(lk(6,[chain([["rkm.narrow"],ro],[[dc]],[],0,b)]))]
    pre=[x for x in ("uni17C1","uni17C2","uni17C3") if x in gm]
    c1=add(lk(1,[sub({x:x+".rkm" for x in pre})]));c2=add(lk(1,[sub({ro[0]:ro[0]+".rkm"})]))
    top+=[add(lk(6,[chain([],[pre],[ro],0,c1)])),add(lk(6,[chain([[x+".rkm" for x in pre]],[ro],[],0,c2)]))]
    top.append(add(lk(6,[chain([],[[dc]],[[x for x in order if x.startswith("uni17B8")]],0,b)])))
    if f["GDEF"].table.GlyphClassDef:f["GDEF"].table.GlyphClassDef.classDefs["rkm.none"]=3
    m=ot.MultipleSubst();m.Format=1;m.mapping={AA:[]};top.append(add(lk(2,[m])))
    g.LookupList.Lookup+=L;g.LookupList.LookupCount=len(g.LookupList.Lookup)
    fr=ot.FeatureRecord();fr.FeatureTag="psts";fr.Feature=ot.Feature();fr.Feature.FeatureParams=None;fr.Feature.LookupListIndex=top;fr.Feature.LookupCount=len(top)
    # one psts per language: join ours to the font's own
    done=set();ls=[]
    for s in g.ScriptList.ScriptRecord:
        if s.ScriptTag in("khmr",):
            ls+= [x for x in [s.Script.DefaultLangSys]+[r.LangSys for r in s.Script.LangSysRecord] if x]
    assert ls,[s.ScriptTag for s in g.ScriptList.ScriptRecord]
    recs=g.FeatureList.FeatureRecord;own=None
    for x in ls:
        hit=[i for i in x.FeatureIndex if recs[i].FeatureTag=="psts"]
        if hit:
            for i in hit:
                if i not in done:
                    done.add(i);F=recs[i].Feature;F.LookupListIndex=sorted(set(F.LookupListIndex)|set(top));F.LookupCount=len(F.LookupListIndex)
        else:
            if own is None:recs.append(fr);own=len(recs)-1
            x.FeatureIndex.append(own);x.FeatureCount=len(x.FeatureIndex)
    g.FeatureList.FeatureCount=len(recs)
    f.save(p);print(p,"psts joined",len(done),"new",own)
