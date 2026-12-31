/**
 * Minimal WAV codec (PCM 16/24/32 + float 32, interleaved, little-endian).
 *
 * The live app decodes compressed audio with `AudioContext.decodeAudioData`;
 * this module exists for the parts where we already have uncompressed PCM —
 * test fixtures, cache round-trips, and the headless analysis path — so the
 * engine's audio truly flows through encode -> decode -> graph in tests.
 */

export interface DecodedWav {
  sampleRate: number;
  channels: Float32Array[];
}

export function encodeWav(channels: Float32Array[], sampleRate: number): Uint8Array {
  if (channels.length === 0) throw new RangeError('encodeWav needs at least one channel');
  const frames = channels[0]!.length;
  if (!Number.isInteger(sampleRate) || sampleRate <= 0) throw new RangeError(`invalid sampleRate ${sampleRate}`);
  const bytesPerFrame = 2 * channels.length;
  const dataBytes = frames * bytesPerFrame;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);

  const ascii = (offset: number, text: string) => {
    for (let i = 0; i < text.length; i += 1) view.setUint8(offset + i, text.charCodeAt(i));
  };
  ascii(0, 'RIFF');
  view.setUint32(4, 36 + dataBytes, true);
  ascii(8, 'WAVE');
  ascii(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true); // PCM
  view.setUint16(22, channels.length, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * bytesPerFrame, true);
  view.setUint16(32, bytesPerFrame, true);
  view.setUint16(34, 16, true);
  ascii(36, 'data');
  view.setUint32(40, dataBytes, true);

  let offset = 44;
  for (let frame = 0; frame < frames; frame += 1) {
    for (const channel of channels) {
      const sample = Math.round(clampSample(channel[frame] ?? 0) * 32767);
      view.setInt16(offset, sample, true);
      offset += 2;
    }
  }
  return new Uint8Array(buffer);
}

function clampSample(value: number): number {
  if (Number.isNaN(value)) return 0;
  return Math.min(Math.max(value, -1), 1);
}

export function decodeWav(bytes: Uint8Array): DecodedWav {
  if (bytes.length < 44) throw new Error('wav too short for a canonical header');
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const tag = (offset: number) => String.fromCharCode(view.getUint8(offset), view.getUint8(offset + 1), view.getUint8(offset + 2), view.getUint8(offset + 3));
  if (tag(0) !== 'RIFF' || tag(8) !== 'WAVE') throw new Error('not a RIFF/WAVE file');

  let sampleRate = 0;
  let channelsCount = 0;
  let bits = 0;
  let format = 0;
  let dataOffset = -1;
  let dataBytes = 0;

  let cursor = 12;
  while (cursor + 8 <= bytes.length) {
    const chunkTag = tag(cursor);
    const size = view.getUint32(cursor + 4, true);
    const body = cursor + 8;
    if (chunkTag === 'fmt ') {
      format = view.getUint16(body, true);
      channelsCount = view.getUint16(body + 2, true);
      sampleRate = view.getUint32(body + 4, true);
      bits = view.getUint16(body + 14, true);
      if (format === 0xfffe) format = view.getUint16(body + 24, true) === 3 ? 3 : 1; // WAVE_FORMAT_EXTENSIBLE
    } else if (chunkTag === 'data') {
      dataOffset = body;
      dataBytes = Math.min(size, bytes.length - body);
    }
    cursor = body + size + (size % 2); // chunks are word-aligned
  }

  if (sampleRate <= 0 || channelsCount <= 0) throw new Error('wav has no fmt chunk');
  if (dataOffset < 0) throw new Error('wav has no data chunk');
  if (format !== 1 && format !== 3) throw new Error(`unsupported wav format ${format} (only PCM and IEEE float)`);
  const bytesPerSample = bits / 8;
  if (![1, 2, 3, 4].includes(bytesPerSample)) throw new Error(`unsupported bit depth ${bits}`);

  const stride = channelsCount * bytesPerSample;
  const frames = Math.floor(dataBytes / stride);
  const channels: Float32Array[] = Array.from({ length: channelsCount }, () => new Float32Array(frames));
  for (let frame = 0; frame < frames; frame += 1) {
    for (let ch = 0; ch < channelsCount; ch += 1) {
      const at = dataOffset + frame * stride + ch * bytesPerSample;
      channels[ch]![frame] = readSample(view, format, bytesPerSample, at);
    }
  }
  return { sampleRate, channels };
}

function readSample(view: DataView, format: number, bytes: number, offset: number): number {
  if (format === 3) {
    if (bytes === 4) return view.getFloat32(offset, true);
    if (bytes === 8) return view.getFloat64(offset, true);
    throw new Error(`unsupported float width ${bytes * 8}`);
  }
  switch (bytes) {
    case 1:
      return (view.getUint8(offset) - 128) / 128;
    case 2:
      return view.getInt16(offset, true) / 32768;
    case 3: {
      const raw = (view.getUint8(offset) | (view.getUint8(offset + 1) << 8) | (view.getUint8(offset + 2) << 16)) << 8;
      return raw / 2147483648;
    }
    case 4:
      return view.getInt32(offset, true) / 4294967296;
    default:
      throw new Error(`unsupported PCM width ${bytes * 8}`);
  }
}

/** Wrap raw channel PCM into something that satisfies `AudioBufferLike`. */
export function bufferLike(channels: Float32Array[], sampleRate: number): import('./ports').AudioBufferLike {
  return {
    length: channels[0]?.length ?? 0,
    sampleRate,
    numberOfChannels: channels.length,
    getChannelData(channel: number) {
      const data = channels[channel];
      if (!data) throw new RangeError(`channel ${channel} out of range`);
      return data;
    },
  };
}
