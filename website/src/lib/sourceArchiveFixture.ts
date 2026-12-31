// Builds the archives that the source viewer's tests read.
import { deflateRawSync, crc32 as zlibCrc32 } from "node:zlib";

interface FixtureFile {
    name: string;
    data: Uint8Array;
    method: 0 | 8;
    // The effort of method 8; 0 stores the text in a deflate stream.
    level?: number;
}

export function fixtureFile(
    name: string,
    text: string,
    method: 0 | 8,
    level?: number,
): FixtureFile {
    return { name, data: new TextEncoder().encode(text), method, level };
}

// Builds a profile archive: contiguous local records, then the central
// directory, then the 22-byte EOCD. Sizes, CRCs, and offsets are real;
// fields the parser ignores (times, versions) stay zero.
export function buildArchive(files: FixtureFile[]): Uint8Array {
    const encoder = new TextEncoder();
    const locals: Uint8Array[] = [];
    const centrals: Uint8Array[] = [];
    let offset = 0;
    for (const file of files) {
        const name = encoder.encode(file.name);
        const compressed =
            file.method === 8
                ? deflateRawSync(file.data, { level: file.level })
                : file.data;
        const local = new Uint8Array(30 + name.length + compressed.length);
        const lv = new DataView(local.buffer);
        lv.setUint32(0, 0x04034b50, true);
        lv.setUint16(8, file.method, true);
        lv.setUint32(14, zlibCrc32(file.data), true);
        lv.setUint32(18, compressed.length, true);
        lv.setUint32(22, file.data.length, true);
        lv.setUint16(26, name.length, true);
        local.set(name, 30);
        local.set(compressed, 30 + name.length);
        locals.push(local);

        const central = new Uint8Array(46 + name.length);
        const cv = new DataView(central.buffer);
        cv.setUint32(0, 0x02014b50, true);
        cv.setUint16(10, file.method, true);
        cv.setUint32(16, zlibCrc32(file.data), true);
        cv.setUint32(20, compressed.length, true);
        cv.setUint32(24, file.data.length, true);
        cv.setUint16(28, name.length, true);
        cv.setUint32(42, offset, true);
        central.set(name, 46);
        centrals.push(central);
        offset += local.length;
    }
    const cdSize = centrals.reduce((sum, c) => sum + c.length, 0);
    const eocd = new Uint8Array(22);
    const ev = new DataView(eocd.buffer);
    ev.setUint32(0, 0x06054b50, true);
    ev.setUint16(8, files.length, true);
    ev.setUint16(10, files.length, true);
    ev.setUint32(12, cdSize, true);
    ev.setUint32(16, offset, true);
    const archive = new Uint8Array(offset + cdSize + 22);
    let at = 0;
    for (const part of [...locals, ...centrals, eocd]) {
        archive.set(part, at);
        at += part.length;
    }
    return archive;
}
