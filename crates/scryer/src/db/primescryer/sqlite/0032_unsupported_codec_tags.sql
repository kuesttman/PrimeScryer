-- Preserve user definitions and their assignments when reserving the codes.
UPDATE ps_file_tag_definitions
   SET code = code || '_' || UPPER(REPLACE(id, '-', '_'))
 WHERE (code = 'UNSUPPORTED_VIDEO_CODEC' AND id <> 'system:unsupported_video_codec')
    OR (code = 'UNSUPPORTED_AUDIO_CODEC' AND id <> 'system:unsupported_audio_codec');

INSERT INTO ps_file_tag_definitions (id, code, color, symbol)
VALUES ('system:unsupported_video_codec', 'UNSUPPORTED_VIDEO_CODEC', 'purple', 'codec'),
       ('system:unsupported_audio_codec', 'UNSUPPORTED_AUDIO_CODEC', 'purple', 'codec')
ON CONFLICT (id) DO UPDATE SET code = excluded.code, color = excluded.color,
    symbol = excluded.symbol, name = NULL, created_by = NULL;
