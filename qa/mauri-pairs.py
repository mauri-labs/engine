#!/usr/bin/env python3
"""Exercise the same isolated fixtures through CLI and long-lived MCP."""
import json
import runpy
import sys
import tempfile
from pathlib import Path

QA = Path(__file__).resolve().parent
catalog = runpy.run_path(str(QA / 'mauri-catalog.py'))


class Pair:
    def __init__(self, binary, root):
        self.binary = binary
        self.root = root
        self.env = catalog['isolate_env'](root)
        self.paths = (root / 'cli' / 'game', root / 'mcp' / 'game')
        for path in self.paths:
            path.mkdir(parents=True)
        self.mcp = catalog['Mcp'](binary, self.paths[1], self.env, root)
        self.passed = []
        self.rejections = []

    def write(self, rel, data):
        for path in self.paths:
            target = path / rel
            target.parent.mkdir(exist_ok=True, parents=True)
            target.write_bytes(data)

    def read(self, rel):
        a, b = [(p / rel).read_bytes() for p in self.paths]
        assert a == b, rel
        return a

    def compare_files(self):
        def files(root):
            return sorted(p.relative_to(root) for p in root.rglob('*')
                          if p.is_file() and '.engine-cache' not in p.parts)
        left, right = map(files, self.paths)
        assert left == right, set(left) ^ set(right)
        for path in left:
            self.read(path)
        return len(left)

    def check(self, name, args, success):
        left = catalog['call_error'](self.binary, self.env, self.root, self.paths[0], name, args)
        right = catalog['mcp_error'](self.mcp, name, args)
        assert left['ok'] == right['ok'] == success, (name, left, right)
        if success:
            a = json.loads(left['stdout'])
            text = right['result']['content'][0]['text']
            b = text if isinstance(a, str) else json.loads(text)
            self.passed.append(name)
        else:
            a, b = left['error'], right['error']
            assert a and b
            self.rejections.append(name)
        def normalize(value, root):
            return json.dumps(value, sort_keys=True).replace(json.dumps(str(root))[1:-1], '<root>')
        assert normalize(a, self.paths[0]) == normalize(b, self.paths[1]), (name, a, b)
        return a

    def call(self, name, args):
        return self.check(name, args, True)

    def reject(self, name, args):
        return self.check(name, args, False)


def basic(pair):
    eye = dict(id='eye', pixel=[120, 40], depth=0.5, actual=[0.23, 0.64, 0.5])
    sketch = dict(origin=[100, 100], pixelsPerMeter=100, points=[eye])
    result = pair.call('asset_landmarks', sketch)['points'][0]
    assert result['position'] == [0.2, 0.6, 0.5]
    assert result['projected'] == [123, 36] and result['errorPx'] == 5
    pair.reject('asset_landmarks', dict(sketch, points=[eye, eye]))
    assert 'tactics' in pair.call('starter', {})['genres']
    pair.call('project_recover', {})
    source = {'path': 'src/logic.rs', 'content': '// пример\n'}
    initial = pair.call('game_revision', {})
    pair.call('write_file', source)
    assert pair.call('game_revision', {})['source'] != initial['source']
    assert pair.call('read_file', {'path': source['path']}) == source['content']
    pair.reject('write_file', {'path': '../out.rs', 'content': 'bad'})
    assert source['path'] in pair.call('project_info', {})['files']
    before = {'owners': ['room'], 'resources': [{'id': 'mesh', 'owner': 'room', 'bytes': 32}],
              'subscriptions': []}
    frame = {'camera': {'eye': [0, 7, 16], 'target': [0, 0, 0], 'fov': 48},
             'entities': [{'id': 'bot', 'position': [1, 1, 0], 'visible': True}]}
    capture = {'lifetime': {'before': before, 'after': dict(before, owners=[])}, 'frames': [frame]}
    path = 'captures/test.json'
    pair.write(path, json.dumps(capture).encode())
    assert pair.call('lifetime_report', {'path': path})['orphaned']['resources'] == ['mesh']
    assert pair.call('frame_report', {'path': path})['frames'][0]['visible'] == ['bot']


def main():
    if not __debug__:
        raise RuntimeError('Assertions must be enabled')
    binary = Path(sys.argv[1]).resolve(strict=True)
    groups = sys.argv[2:] or ['basic', 'project', 'content', 'import', 'scene', 'kit']
    passed = set()
    for group in groups:
        exercise = basic if group == 'basic' else runpy.run_path(str(QA / f'mauri_check_{group}.py'))['exercise']
        with tempfile.TemporaryDirectory() as tmp:
            pair = Pair(binary, Path(tmp).resolve())
            try:
                exercise(pair)
                print(json.dumps(dict(group=group, calls=len(pair.passed), rejected=len(pair.rejections),
                                      files=pair.compare_files(), tools=sorted(set(pair.passed)))))
                passed.update(pair.passed)
            finally:
                pair.mcp.close()
    print(json.dumps(dict(tools=len(passed))))


if __name__ == '__main__':
    main()
