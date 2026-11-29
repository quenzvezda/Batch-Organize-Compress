import itertools, geom
from geom import RR, TILT
def measure(w,h,x1,y0,cx,cy):
    back=RR.box(x1-w,y0,x1,y0+h); fr=RR(cx,cy,w,h,rot=TILT,role="a",knock=4)
    m=geom.Mark("t","t","A",[back,fr])
    bx=[back.bbox(),fr.bbox()]
    X0=min(b[0] for b in bx);Y0=min(b[1] for b in bx);X1=max(b[2] for b in bx);Y1=max(b[3] for b in bx)
    if X0<4 or Y0<4 or X1>44 or Y1>44: return None
    vis=lambda x,y: back.sdf(x,y)<0 and fr.sdf(x,y,grow=4)>0
    # top band: height at x = back.x0+ (w*0.25)
    xa=x1-w+w*0.3
    ys=[y*0.1 for y in range(0,480) if vis(xa,y*0.1)]
    if not ys: return None
    top=max(ys)-min(ys)
    cols=[]
    for yy in (y0+h*0.45,y0+h*0.75):
        xs=[x*0.1 for x in range(0,480) if vis(x*0.1,yy)]
        cols.append(max(xs)-min(xs) if xs else 0)
    return top,cols,(X0+X1)/2,(Y0+Y1)/2,(X0,Y0,X1,Y1),m
res=[]
for w,h in [(20,26),(20,27),(22,28),(21,28),(20,28),(22,27)]:
    for x1 in (42,43,44):
        for cx2 in range(8,26):
            for cy2 in range(40,70):
                cx,cy=cx2,cy2/2
                r=measure(w,h,x1,4,cx,cy)
                if not r: continue
                top,cols,mx,my,bb,m=r
                if min(cols)<6 or top<6: continue
                score=abs(top-cols[0])+abs(mx-24)*2+abs(my-24)*2+abs(cols[0]-cols[1])*0.5
                res.append((score,w,h,x1,cx,cy,round(top,1),[round(c,1) for c in cols],round(mx,1),round(my,1)))
res.sort()
for r in res[:15]: print(r)
