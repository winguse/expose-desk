// Draws HDR video with WebGPU. A 2D canvas and imported BT.2100 video would both lose the highlights.

let device = null;

function open(canvas) {
  const context = canvas.getContext('webgpu');
  context.configure({ device, format: 'rgba16float', colorSpace: 'display-p3', toneMapping: { mode: 'extended' } });
  return context;
}

/** True if this browser can draw brighter than white. The screen can still be SDR. */
export async function hdrSupported() {
  try {
    const adapter = await navigator.gpu.requestAdapter();
    device = await adapter.requestDevice();
    return open(document.createElement('canvas')).getConfiguration().toneMapping.mode === 'extended';
  } catch {
    return false;
  }
}

// The video says that it is sRGB, so the browser does not change its values. They are Display P3 with
// the PQ curve, and 100 nits is the white of the Mac.
const SHADER = `
@group(0) @binding(0) var near: sampler;
@group(0) @binding(1) var video: texture_external;
struct Point { @builtin(position) at: vec4f, @location(0) uv: vec2f }
@vertex fn corner(@builtin(vertex_index) i: u32) -> Point {
  let p = vec2f(f32((i << 1) & 2), f32(i & 2));
  return Point(vec4f(p.x * 2 - 1, 1 - p.y * 2, 0, 1), p);
}
@fragment fn color(p: Point) -> @location(0) vec4f {
  let e = pow(textureSampleBaseClampToEdge(video, near, p.uv).rgb, vec3f(1 / 78.84375));
  let nits = 10000 * pow(max(e - 0.8359375, vec3f(0)) / (18.8515625 - 18.6875 * e), vec3f(1 / 0.1593017578125));
  let c = nits / 100;
  return vec4f(select(1.055 * pow(c, vec3f(1 / 2.4)) - 0.055, 12.92 * c, c <= vec3f(0.0031308)), 1);
}`;

/** Returns a function that draws a VideoFrame. Calls `lost` if the GPU stops, for example in the background on a phone. */
export function hdrPainter(canvas, lost) {
  const context = open(canvas);
  device.lost.then(lost);
  const module = device.createShaderModule({ code: SHADER });
  const pipeline = device.createRenderPipeline({
    layout: 'auto',
    vertex: { module },
    fragment: { module, targets: [{ format: 'rgba16float' }] },
  });
  const layout = pipeline.getBindGroupLayout(0);
  const sampler = device.createSampler();
  return (frame) => {
    const commands = device.createCommandEncoder();
    const pass = commands.beginRenderPass({
      colorAttachments: [{ view: context.getCurrentTexture().createView(), loadOp: 'clear', storeOp: 'store' }],
    });
    pass.setPipeline(pipeline);
    const video = device.importExternalTexture({ source: frame });
    pass.setBindGroup(0, device.createBindGroup({ layout, entries: [{ binding: 0, resource: sampler }, { binding: 1, resource: video }] }));
    pass.draw(3);
    pass.end();
    device.queue.submit([commands.finish()]);
  };
}
