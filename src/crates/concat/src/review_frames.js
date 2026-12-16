async function reviewFrames(path, {start = 0, end, count = 6, times} = {}) {
    const r = await tools.mcp__bobbycat__timeline_read({path});
    if (r.isError) throw Error("读取时间线失败，请核对打开的工程");
    const {timeline:t, project:p} = r.structuredContent ?? JSON.parse(r.content[0].text);
    end ??= t.duration;
    if (!(Number.isFinite(start) && Number.isFinite(end) && start >= 0 && end > start && end <= t.duration))
        throw Error("请先放置片段，区间必须位于时间线内");
    if (times === undefined && Number.isInteger(count) && count >= 1 && count <= 8)
        times = Array.from({length:count}, (_,i) => start + (end-start)*(i+0.5)/count);
    if (!Array.isArray(times) || !times.length || times.length > 8 ||
        times.some(s => !Number.isFinite(s) || s < start || s >= end))
        throw Error("请选择 1 到 8 个区间内的时间点，不能取结束点");
    const scale = Math.min(1, 320 / Math.max(p.width,p.height));
    const size = n => Math.max(1, Math.round(n * scale));
    for (const time of [...new Set(times)].sort((a,b) => a-b)) {
        const frame = await tools.mcp__bobbycat__preview_frame({path,time,width:size(p.width),height:size(p.height)});
        const png = frame.content?.find(c => c.type === "image" && c.mimeType === "image/png" && c.data);
        if (frame.isError || !png) throw Error("无法预览 " + time.toFixed(3) + " 秒，请检查素材");
        const clips = t.clips.filter(c => c.start <= time && time < c.end &&
            !t.tracks.some(track => track.id === c.track && track.hidden))
            .map(c => ({id:c.id, start:c.start, end:c.end}));
        text({seconds:time, clips});
        image(png);
    }
}
