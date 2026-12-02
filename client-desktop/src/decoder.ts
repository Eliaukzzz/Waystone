/**
 * Hardware-accelerated Annex-B H.264 / H.265 video decoder built on WebCodecs.
 *
 * Receives binary packets from Tauri's IPC channel:
 *   [0]      flags (bit 0 = keyframe)
 *   [1..9]   rtp_time (u64 LE, 90 kHz clock)
 *   [9..]    Annex-B access unit bytes
 */

export interface RenderMetrics {
  videoWidth: number;
  videoHeight: number;
  fps: number;
}

export class AnnexBDecoder {
  private canvas: HTMLCanvasElement;
  private ctx: CanvasRenderingContext2D | null;
  private codec: "h264" | "h265";
  private decoder: VideoDecoder | null = null;
  private configured = false;
  private awaitingKey = true;
  private frameCount = 0;
  private lastFpsAt = performance.now();
  private currentFps = 0;
  private videoWidth = 0;
  private videoHeight = 0;
  private onMetrics?: (metrics: RenderMetrics) => void;
  private onError?: (message: string) => void;

  constructor(
    canvas: HTMLCanvasElement,
    codec: "h264" | "h265",
    onMetrics?: (metrics: RenderMetrics) => void,
    onError?: (message: string) => void,
  ) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d", { alpha: false });
    this.codec = codec;
    this.onMetrics = onMetrics;
    this.onError = onError;
  }

  pushPacket(raw: ArrayBuffer | Uint8Array): void {
    const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    if (bytes.length <= 9) return;
    const keyframe = (bytes[0] & 1) === 1;
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const rtpLo = view.getUint32(1, true);
    const rtpHi = view.getUint32(5, true);
    const rtpTime = rtpHi * 0x1_0000_0000 + rtpLo;
    const timestampUs = Math.round((rtpTime * 1_000_000) / 90_000);
    const data = bytes.subarray(9);

    if (this.awaitingKey && !keyframe) {
      return;
    }

    if (!this.configured) {
      if (!this.ensureDecoder()) return;
    }
    if (!this.decoder || this.decoder.state !== "configured") return;

    this.awaitingKey = false;
    try {
      const chunk = new EncodedVideoChunk({
        type: keyframe ? "key" : "delta",
        timestamp: timestampUs,
        data,
      });
      this.decoder.decode(chunk);
    } catch (err) {
      this.awaitingKey = true;
      this.onError?.(`Decode error: ${String(err)}`);
    }
  }

  private ensureDecoder(): boolean {
    if (typeof VideoDecoder === "undefined") {
      this.onError?.("WebCodecs VideoDecoder is unavailable in this WebView.");
      return false;
    }
    try {
      this.decoder = new VideoDecoder({
        output: (frame) => this.renderFrame(frame),
        error: (err) => {
          this.awaitingKey = true;
          this.onError?.(`Decoder error: ${err.message}`);
        },
      });
      const codecString =
        this.codec === "h265" ? "hev1.1.6.L120.90" : "avc1.640028";
      const config: VideoDecoderConfig = {
        codec: codecString,
        optimizeForLatency: true,
        hardwareAcceleration: "prefer-hardware",
      };
      // Request Annex-B framing for AVC/HEVC when supported by WebCodecs.
      (config as VideoDecoderConfig & { avc?: { format: string }; hevc?: { format: string } }).avc =
        this.codec === "h264" ? { format: "annexb" } : undefined;
      (config as VideoDecoderConfig & { hevc?: { format: string } }).hevc =
        this.codec === "h265" ? { format: "annexb" } : undefined;

      this.decoder.configure(config);
      this.configured = true;
      return true;
    } catch (err) {
      this.onError?.(`VideoDecoder init failed: ${String(err)}`);
      return false;
    }
  }

  private renderFrame(frame: VideoFrame): void {
    const w = frame.displayWidth || frame.codedWidth;
    const h = frame.displayHeight || frame.codedHeight;
    if (w > 0 && h > 0 && (this.canvas.width !== w || this.canvas.height !== h)) {
      this.canvas.width = w;
      this.canvas.height = h;
      this.videoWidth = w;
      this.videoHeight = h;
    }
    if (this.ctx) {
      this.ctx.drawImage(frame, 0, 0, this.canvas.width, this.canvas.height);
    }
    frame.close();

    this.frameCount += 1;
    const now = performance.now();
    const dt = now - this.lastFpsAt;
    if (dt >= 1000) {
      this.currentFps = Math.round((this.frameCount * 1000) / dt);
      this.frameCount = 0;
      this.lastFpsAt = now;
      this.onMetrics?.({
        videoWidth: this.videoWidth,
        videoHeight: this.videoHeight,
        fps: this.currentFps,
      });
    }
  }

  close(): void {
    try {
      this.decoder?.close();
    } catch {
      // ignore close errors
    }
    this.decoder = null;
    this.configured = false;
  }
}

/**
 * Computes normalized (0..1, 0..1) cursor coordinates inside the letterboxed
 * video canvas so clicks land accurately regardless of window aspect ratio.
 */
export function mapClientPointToNormalized(
  canvas: HTMLCanvasElement,
  clientX: number,
  clientY: number,
): { x: number; y: number } | null {
  const rect = canvas.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return null;
  const videoW = canvas.width || rect.width;
  const videoH = canvas.height || rect.height;
  const videoAspect = videoW / videoH;
  const boxAspect = rect.width / rect.height;

  let drawW = rect.width;
  let drawH = rect.height;
  let offsetX = 0;
  let offsetY = 0;
  if (boxAspect > videoAspect) {
    drawW = rect.height * videoAspect;
    offsetX = (rect.width - drawW) / 2;
  } else {
    drawH = rect.width / videoAspect;
    offsetY = (rect.height - drawH) / 2;
  }

  const x = (clientX - rect.left - offsetX) / drawW;
  const y = (clientY - rect.top - offsetY) / drawH;
  return {
    x: Math.max(0, Math.min(1, x)),
    y: Math.max(0, Math.min(1, y)),
  };
}
