"""Build Rayu Khmer Mono: JetBrains Mono with the Khmer letters of Kantumruy Pro.

See ../README.md for how to run it.
"""
import sys,os
sys.path.insert(0,os.path.dirname(os.path.abspath(__file__)))
from khmer_cells import cellfit
from khmer_joining import fix
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
from fontTools.subset import Subsetter, Options
from fontTools.merge import Merger
from fontTools.ttLib.scaleUpem import scale_upem
for name,w in(("Regular",400),("Bold",700)):
    k=cellfit((w,480 if w==400 else 700)); m=instantiateVariableFont(TTFont("dl/m.ttf"),{"wght":w})
    o=Options();o.layout_features=["*"];o.glyph_names=True;o.notdef_outline=True;o.name_IDs=["*"];o.hinting=False
    s=Subsetter(o);s.populate(unicodes=[*range(0x1780,0x17de),*range(0x17e0,0x17ea),0x25cc],glyphs=[g for g in k.getGlyphOrder() if g.endswith(".rkm")]);s.subset(k)
    k.save("out/_k.ttf");k=TTFont("out/_k.ttf")
    o=Options();o.layout_features=["ccmp","locl","mark","mkmk"];o.glyph_names=True;o.name_IDs=["*"];o.hinting=False;o.notdef_outline=True
    s=Subsetter(o);s.populate(unicodes=[u for u in m.getBestCmap() if u!=0x25cc]);s.subset(m)
    for t in(k,m):
        for tag in("STAT","MVAR","HVAR","avar","gasp","DSIG","meta"):
            if tag in t:del t[tag]
    m.save("out/_m.ttf");k.save("out/_k.ttf")
    f=Merger().merge(["out/_m.ttf","out/_k.ttf"]);mm=TTFont("out/_m.ttf")
    for tab,flds in(("hhea",("ascent","descent","lineGap")),("OS/2",("sTypoAscender","sTypoDescender","sTypoLineGap","usWinAscent","usWinDescent","sxHeight","sCapHeight","xAvgCharWidth","panose"))):
        for x in flds:setattr(f[tab],x,getattr(mm[tab],x))
    f["post"].isFixedPitch=1
    fam="Rayu Khmer Mono";ps=f"RayuKhmerMono-{name}";n=f["name"];n.names=[]
    for i,v in((0,"Copyright 2020 The JetBrains Mono Project Authors (https://github.com/JetBrains/JetBrainsMono). Copyright 2022 The Kantumruy Pro Project Authors (https://github.com/googlefonts/kantumruy)."),(1,fam),(2,name),(3,"1.1;"+ps),(4,f"{fam} {name}"),(5,"Version 1.100"),(6,ps),(13,"This Font Software is licensed under the SIL Open Font License, Version 1.1."),(14,"https://openfontlicense.org")):
        n.setName(v,i,3,1,0x409);n.setName(v,i,1,0,0)
    b=name=="Bold";f["OS/2"].usWeightClass=w;f["OS/2"].fsSelection=(0x20 if b else 0x40)|(f["OS/2"].fsSelection&0x80);f["head"].macStyle=1 if b else 0
    f.save(f"out/{ps}.ttf");print(ps,len(f.getGlyphOrder()),f["maxp"].numGlyphs)
    fix(f"out/{ps}.ttf")
