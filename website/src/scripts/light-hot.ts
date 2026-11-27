/**
 * The light's HDR core (guides.ts). On a screen that shows more than paper
 * white, a warm yellow brighter than white sits at the middle of the light,
 * seen only through the same ground as its colours: the construction's
 * lines, the screens' dots, the big words' outlines. It is drawn with WebGPU
 * on a canvas whose colours may go past white (rgba16float, tone mapping
 * "extended"); the ground arrives each frame as a texture copied from the
 * light's own canvas, before that canvas is coloured. Where WebGPU cannot go
 * past white there is no core, and the light keeps its colours alone.
 *
 * After Aldus's pointer light (its public site's), whose core this is.
 * One device serves every core on the page; a lost device is made again for
 * the next core that asks. The little of WebGPU used is typed here.
 */

type Buffer = { destroy(): void };
type Texture = { createView(): unknown; destroy(): void };
type Pipeline = { getBindGroupLayout(i: number): unknown };
type Pass = { setPipeline(p: Pipeline): void; setBindGroup(i: number, g: unknown): void; draw(n: number): void; end(): void };
type Device = {
	createShaderModule(d: { code: string }): unknown;
	createRenderPipelineAsync(d: unknown): Promise<Pipeline>;
	createBuffer(d: { size: number; usage: number }): Buffer;
	createTexture(d: { size: [number, number]; format: string; usage: number }): Texture;
	createBindGroup(d: unknown): unknown;
	createCommandEncoder(): { beginRenderPass(d: unknown): Pass; finish(): unknown };
	queue: {
		writeBuffer(b: Buffer, at: number, data: Float32Array): void;
		submit(list: unknown[]): void;
		copyExternalImageToTexture(src: { source: HTMLCanvasElement }, dst: { texture: Texture }, size: [number, number]): void;
	};
	lost: Promise<unknown>;
};
type Context = {
	configure(d: unknown): void;
	unconfigure(): void;
	getConfiguration?(): { toneMapping?: { mode?: string } } | null;
	getCurrentTexture(): { createView(): unknown };
};
type Gpu = { device: Device; pipeline: Pipeline };

export interface Core {
	/** Centre in the canvas's device pixels. */
	x: number;
	y: number;
	/** Radius, device pixels. */
	r: number;
	/** Strength, 0 to 1. */
	a: number;
}

// Usages, by value.
const BUF_COPY_DST = 0x08;
const BUF_UNIFORM = 0x40;
const TEX_COPY_DST = 0x02;
const TEX_BINDING = 0x04;
const TEX_RENDER = 0x10;

/** #ffe14a at four times paper white, in the canvas's extended sRGB. */
const YELLOW = [1.824, 1.615, 0.556, 1];

const WGSL = /* wgsl */ `
struct U { centre: vec2f, radius: f32, a: f32, colour: vec4f }
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var ground: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  return vec4f(p * 2.0 - 1.0, 0.0, 1.0);
}

// Full only at the very middle, then falling off slowly.
fn fall(d: f32) -> f32 {
  var D = array<f32, 7>(0.0, 0.12, 0.26, 0.42, 0.6, 0.8, 1.0);
  var A = array<f32, 7>(1.0, 0.74, 0.46, 0.25, 0.11, 0.035, 0.0);
  for (var i = 1; i < 7; i++) {
    if (d <= D[i]) { return mix(A[i - 1], A[i], (d - D[i - 1]) / (D[i] - D[i - 1])); }
  }
  return 0.0;
}

@fragment fn fs(@builtin(position) pos: vec4f) -> @location(0) vec4f {
  let m = textureLoad(ground, vec2i(pos.xy), 0).a;
  let a = fall(length(pos.xy - u.centre) / u.radius) * u.a * m;
  return vec4f(u.colour.rgb * a, a);
}
`;

let gpu: Promise<Gpu | null> | null = null;

function getGpu() {
	return (gpu ??= (async (): Promise<Gpu | null> => {
		const nav = navigator as Navigator & { gpu?: { requestAdapter(): Promise<{ requestDevice(): Promise<Device> } | null> } };
		const adapter = await nav.gpu?.requestAdapter();
		if (!adapter) return null;
		const device = await adapter.requestDevice();
		void device.lost.then(() => {
			gpu = null;
		});
		const shader = device.createShaderModule({ code: WGSL });
		const pipeline = await device.createRenderPipelineAsync({
			layout: 'auto',
			vertex: { module: shader, entryPoint: 'vs' },
			fragment: { module: shader, entryPoint: 'fs', targets: [{ format: 'rgba16float' }] },
			primitive: { topology: 'triangle-list' },
		});
		return { device, pipeline };
	})().catch(() => null));
}

/** One light's core: a canvas over the light's own, the same size and place. */
export class Hot {
	readonly canvas = document.createElement('canvas');
	private mode: 'wait' | 'gpu' | 'off' = 'wait';
	private g: Gpu | null = null;
	private ctx: Context | null = null;
	private uni: Buffer | null = null;
	private tex: Texture | null = null;
	private bind: unknown = null;
	private px = 0;
	private lit = false;
	private gone = false;

	constructor(parent: HTMLElement, redraw: () => void) {
		this.canvas.className = 'guides__hot';
		this.canvas.setAttribute('aria-hidden', 'true');
		this.canvas.hidden = true;
		parent.append(this.canvas);
		void getGpu().then((g) => {
			if (this.gone) return;
			const ctx = g ? (this.canvas.getContext('webgpu') as Context | null) : null;
			if (g && ctx) {
				ctx.configure({ device: g.device, format: 'rgba16float', toneMapping: { mode: 'extended' }, alphaMode: 'premultiplied' });
				// A browser that does not know "extended" holds the canvas at white: no core then.
				if (ctx.getConfiguration?.()?.toneMapping?.mode === 'extended') {
					this.g = g;
					this.ctx = ctx;
					this.uni = g.device.createBuffer({ size: 32, usage: BUF_UNIFORM | BUF_COPY_DST });
					this.mode = 'gpu';
					if (this.px) this.resize(this.px, parseFloat(this.canvas.style.width) || this.px);
					redraw();
					return;
				}
				ctx.unconfigure();
			}
			this.mode = 'off';
			this.canvas.remove();
		});
	}

	/** The canvas's size: device pixels a side, and CSS pixels. */
	resize(px: number, css: number) {
		this.px = px;
		this.canvas.width = this.canvas.height = px;
		this.canvas.style.width = this.canvas.style.height = `${css}px`;
		if (this.mode !== 'gpu' || !this.g) return;
		this.tex?.destroy();
		this.tex = this.g.device.createTexture({ size: [px, px], format: 'rgba8unorm', usage: TEX_COPY_DST | TEX_BINDING | TEX_RENDER });
		this.bind = this.g.device.createBindGroup({
			layout: this.g.pipeline.getBindGroupLayout(0),
			entries: [
				{ binding: 0, resource: { buffer: this.uni } },
				{ binding: 1, resource: this.tex.createView() },
			],
		});
	}

	/** Where it sits in its section: the same translation as the light's canvas. */
	place(at: string) {
		this.canvas.style.transform = `translate(${at})`;
	}

	/** The ground the core is seen through, copied from the light's canvas as it stands. */
	mask(source: HTMLCanvasElement) {
		if (this.mode !== 'gpu' || !this.g || !this.tex) return;
		this.g.device.queue.copyExternalImageToTexture({ source }, { texture: this.tex }, [this.px, this.px]);
	}

	/** Draws the core, or clears when there is none. */
	draw(core: Core | null) {
		if (this.mode !== 'gpu' || !this.g || !this.ctx || !this.tex) return;
		if (!core && !this.lit) return;
		const { device, pipeline } = this.g;
		if (core) {
			device.queue.writeBuffer(this.uni!, 0, new Float32Array([core.x, core.y, core.r, core.a, ...YELLOW]));
			this.canvas.hidden = false;
		}
		const encoder = device.createCommandEncoder();
		const pass = encoder.beginRenderPass({
			colorAttachments: [{ view: this.ctx.getCurrentTexture().createView(), clearValue: { r: 0, g: 0, b: 0, a: 0 }, loadOp: 'clear', storeOp: 'store' }],
		});
		if (core) {
			pass.setPipeline(pipeline);
			pass.setBindGroup(0, this.bind);
			pass.draw(3);
		}
		pass.end();
		device.queue.submit([encoder.finish()]);
		this.lit = Boolean(core);
	}

	hide() {
		this.canvas.hidden = true;
	}

	dispose() {
		this.gone = true;
		if (this.mode === 'gpu') this.ctx?.unconfigure();
		this.tex?.destroy();
		this.uni?.destroy();
		this.canvas.remove();
	}
}
