"""EGL/GLES3 offline software-rendering lab. Packaged shader sources never leave memory."""
import ctypes as c,ctypes.util,os,sys,time,struct,math,json
os.environ.update(EGL_PLATFORM='surfaceless',LIBGL_ALWAYS_SOFTWARE='true',GALLIUM_DRIVER='llvmpipe')
os.environ.setdefault('LP_NUM_THREADS','4')
V,U,I,P,S,B,F=None,c.c_uint,c.c_int,c.c_void_p,c.c_char_p,c.c_ubyte,c.c_float
egl=c.CDLL('libEGL.so.1')
def symbol(lib,name,restype,*args):
    s=getattr(lib,name);s.restype=restype;s.argtypes=args;return s
lookup=symbol(egl,'eglGetProcAddress',P,S)
def api(name,restype,*args):
    address=lookup(name.encode())
    assert address, name
    return c.CFUNCTYPE(restype,*args)(address)
def values(*v):return (I*len(v))(*v)
class Surface:
    def __init__(self,w,h):
        assert w>0 and h>0 and max(w,h)<=4096
        self.w,self.h=w,h
        self.display=d=symbol(egl,'eglGetDisplay',P,P)(None)
        assert d and symbol(egl,'eglInitialize',U,P,P,P)(d,None,None)
        assert symbol(egl,'eglBindAPI',U,U)(0x30a0)
        what=values(0x3033,1,0x3040,0x40,0x3024,8,0x3023,8,0x3022,8,0x3021,8,0x3038)
        config=P();choices=I()
        assert symbol(egl,'eglChooseConfig',U,P,P,P,I,P)(d,what,c.byref(config),1,c.byref(choices)) and choices.value==1
        self.surface=s=symbol(egl,'eglCreatePbufferSurface',P,P,P,P)(d,config,values(0x3057,w,0x3056,h,0x3038))
        assert s
        self.context=ctx=symbol(egl,'eglCreateContext',P,P,P,P,P)(d,config,None,values(0x3098,3,0x3038))
        assert ctx and symbol(egl,'eglMakeCurrent',U,P,P,P,P)(d,s,s,ctx)
        def info(k):return api('glGetString',S,U)(k).decode()
        self.renderer=info(0x1f01);self.version=info(0x1f02)
        assert 'llvmpipe' in self.renderer.lower() and 'OpenGL ES 3.'in self.version
        api('glViewport',V,I,I,I,I)(0,0,w,h)
        self.check()
    def check(self):
        n=api('glGetError',U)()
        assert n==0,hex(n)
    def __enter__(self):return self
    def __exit__(self,*a):
        d=self.display
        symbol(egl,'eglMakeCurrent',U,P,P,P,P)(d,None,None,None)
        symbol(egl,'eglDestroyContext',U,P,P)(d,self.context)
        symbol(egl,'eglDestroySurface',U,P,P)(d,self.surface)
        symbol(egl,'eglTerminate',U,P)(d)
    def program(self,vsrc,fsrc):
        def ok(prefix,idx):
            isl=prefix=='Shader'
            success=I()
            api('glGet'+prefix+'iv',V,U,U,P)(idx,0x8b81 if isl else 0x8b82,c.byref(success))
            if not success:
                logs=c.create_string_buffer(2048)
                api('glGet'+prefix+'InfoLog',V,U,I,P,P)(idx,len(logs),None,logs)
                raise RuntimeError(logs.value.decode(errors='replace')[:780])
        program=api('glCreateProgram',U)()
        for typ,text in ((0x8b31,vsrc),(0x8b30,fsrc)):
            shader=api('glCreateShader',U,U)(typ)
            src=S(text.encode());api('glShaderSource',V,U,I,P,P)(shader,1,c.byref(src),None)
            api('glCompileShader',V,U)(shader);ok('Shader',shader)
            api('glAttachShader',V,U,U)(program,shader)
            api('glDeleteShader',V,U)(shader)
        api('glLinkProgram',V,U)(program);ok('Program',program)
        self.check()
        return program
    def render(self,program,uniforms):
        api('glUseProgram',V,U)(program)
        for k,val in uniforms.items():
            loc=api('glGetUniformLocation',I,U,S)(program,k.encode())
            if loc<0:continue
            if k=='M':api('glUniform1i',V,I,I)(loc,int(val))
            elif isinstance(val,list):api('glUniform'+str(len(val))+'f',V,I,*[F]*len(val))(loc,*val)
            else:api('glUniform1f',V,I,F)(loc,val)
        self.check()
        a=time.monotonic();cpu=time.process_time()
        api('glDrawArrays',V,U,I,I)(4,0,3)
        api('glFinish',V)();self.check()
        b=time.monotonic();used=time.process_time()-cpu
        frame=c.create_string_buffer(self.w*self.h*4)
        api('glReadPixels',V,I,I,I,I,U,U,P)(0,0,self.w,self.h,0x1908,0x1401,frame)
        self.check()
        return frame.raw,b-a,used,time.monotonic()-b
VS='#version 300 es\nvoid main(){vec2 a=vec2((gl_VertexID<<1)&2,gl_VertexID&2);gl_Position=vec4(2.*a-1.,0.,1.);}'
if __name__=='__main__':
    with Surface(32,32)as screen:
        print(screen.renderer,screen.version)
        basic=screen.program(VS,'#version 300 es\nprecision highp float;out vec4 O;void main(){O=vec4(0.,1.,0.,1.);}')
        data,*times=screen.render(basic,{})
        assert data==bytes([0,255,0,255])*1024
        print('validated RGBA readback')
