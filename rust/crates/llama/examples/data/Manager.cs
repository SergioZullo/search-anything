using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;

namespace App.Core
{
    public class Manager
    {
        private readonly ConcurrentDictionary<string, (object Value, DateTime At)> _items = new();
        private readonly ConcurrentDictionary<string, HashSet<string>> _links = new();
        private readonly TimeSpan _ttl;

        public Manager(TimeSpan ttl)
        {
            _ttl = ttl;
        }

        public T Get<T>(string key, Func<T> make, params string[] tags)
        {
            if (_items.TryGetValue(key, out var hit) && DateTime.UtcNow - hit.At < _ttl)
                return (T)hit.Value;

            var value = make();
            _items[key] = (value!, DateTime.UtcNow);
            foreach (var t in tags)
            {
                var set = _links.GetOrAdd(t, _ => new HashSet<string>());
                lock (set) set.Add(key);
            }
            return value;
        }

        public void Drop(string tag)
        {
            if (!_links.TryRemove(tag, out var keys)) return;
            string[] copy;
            lock (keys) copy = keys.ToArray();
            foreach (var k in copy)
                _items.TryRemove(k, out _);
        }

        public int Sweep()
        {
            var old = _items.Where(p => DateTime.UtcNow - p.Value.At >= _ttl).Select(p => p.Key).ToList();
            foreach (var k in old) _items.TryRemove(k, out _);
            return old.Count;
        }
    }
}
