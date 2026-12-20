// Pass 0b, every frame: where each panel can be met, for each bin of planes
// through the camera and the hole (see plane_bins in render.rs).
//
// Every ray's orbit lies in one such plane, and cutting a panel with it
// tells the tracer exactly between which angles the ray can meet the panel
// (panel_cut). Rays in one bin have all but the same plane: one thread per
// bin and panel cuts it at the bin's two edges and its middle, and keeps
// the arc covering all three, measured from the camera's side of the hole
// towards the bin's direction a(chi) = cos(pi chi) a1 + sin(pi chi) a2.
// Written: (start, width, r_far, 0) as panel_cut gives them; width -1
// where the panel is no candidate, -2 where the plane cuts it only between
// those three (the ray cuts it itself), >= PI where every angle has to be
// searched.

@group(0) @binding(0) var<uniform> G: Globals;
@group(0) @binding(1) var<storage, read> panels: array<Panel>;
@group(0) @binding(2) var<storage, read> plane_bins: PlaneBins;
@group(0) @binding(3) var<storage, read_write> plane_arcs: array<vec4<f32>>;

@compute @workgroup_size(64)
fn cs_arcs(@builtin(global_invocation_id) gid: vec3<u32>) {
    let id = gid.x;
    if (id >= PLANE_BINS * ARC_PANELS) {
        return;
    }
    let bin = id / ARC_PANELS;
    let i = id % ARC_PANELS;
    if (i >= u32(G.gbuf.w) || (plane_bins.bins[bin] & (1u << i)) == 0u) {
        plane_arcs[id] = vec4<f32>(0.0, -1.0, 0.0, 0.0);
        return;
    }
    let e1 = normalize(G.cam_pos.xyz);
    var lo = 0.0;
    var hi = 0.0;
    var far = 0.0;
    var found = false;
    for (var k = 0; k < 3; k++) {
        let chi = (f32(bin) + 0.5 * f32(k)) / f32(PLANE_BINS);
        let e2 = cos(PI * chi) * plane_bins.a1.xyz + sin(PI * chi) * plane_bins.a2.xyz;
        let c = panel_cut(panels[i], cross(e1, e2), e1, e2);
        if (c.y < 0.0) {
            continue;
        }
        far = max(far, c.z);
        if (c.y >= PI) {
            plane_arcs[id] = vec4<f32>(0.0, 10.0, 1e9, 0.0);
            return;
        }
        var s = c.x;
        if (found) {
            s += TAU * round((lo - s) / TAU);
            lo = min(lo, s);
            hi = max(hi, s + c.y);
        } else {
            lo = s;
            hi = s + c.y;
            found = true;
        }
    }
    if (!found) {
        plane_arcs[id] = vec4<f32>(0.0, -2.0, 0.0, 0.0);
        return;
    }
    // Between the samples the cut's far end moves a little farther at most.
    plane_arcs[id] = vec4<f32>(lo, min(hi - lo, 10.0), far * 1.01, 0.0);
}
