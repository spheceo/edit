"""Derive the ephemeral encoder interface from this study's existing stream helper."""
from pathlib import Path
root=Path(__file__).resolve().parent
template=(root.parent/'v17/stream.hpp').read_text()
for old,new in [
('c->rc_buffer_size = cfg.buffer;', 'c->rc_buffer_size = 2*cfg.rate;'),
('c->height = H;','c->height = 2*H;'),
('c->sample_aspect_ratio = {1, 1};','c->sample_aspect_ratio = {0, 1};'),
('c->bit_rate = cfg.rate;','c->bit_rate = 0;\n        c->max_b_frames = 0;'),
('check(av_opt_set(c->priv_data, "profile", "high", 0), "profile");','check(av_opt_set(c->priv_data, "crf", cfg.dir.c_str(), 0), "crf");'),
('check(avformat_write_header(oc, nullptr), "header");','check(av_opt_set(oc->priv_data,"movflags","+faststart",0),"movflags");\n        check(avformat_write_header(oc, nullptr), "header");')
]:
    assert template.count(old)==1
    template=template.replace(old,new)
(root/'stream.hpp').write_text(template)
p=root/'convert.cpp'
s=p.read_text()
if '#ifndef FUSED_WORKER' not in s:
    s=s.replace('int main(){','#ifndef FUSED_WORKER\nint main(){').rstrip()+'\n#endif\n'
    p.write_text(s)
