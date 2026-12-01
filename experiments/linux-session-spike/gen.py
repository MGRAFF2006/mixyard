import struct, sys
def wav(path, l, r, seconds=12, rate=48000):
    n = seconds*rate
    data = struct.pack('<ff', l, r) * n
    hdr = b'RIFF' + struct.pack('<I', 36+len(data)) + b'WAVEfmt ' + struct.pack('<IHHIIHH', 16, 3, 2, rate, rate*8, 8, 32) + b'data' + struct.pack('<I', len(data))
    open(path, 'wb').write(hdr + data)
d = sys.argv[1]
wav(d+'/a.wav', 0.5, 0.25)
wav(d+'/b.wav', 0.2, -0.4)
