# ADR 0004 — Segredos de fonte e política de rede

- **Estado:** proposta (`PSC-16`). Aguarda aprovação do dono.
- **Relacionadas:** `PSC-24`, `PSC-28`, `PSC-30`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 4, 9 e 12.

## Contexto

URLs de fonte e de oferta carregam credencial de várias formas: `?username=…&password=…`, segmentos de caminho (`/movie/{usuário}/{senha}/{id}.mp4`) e tokens. O fork é público, e logs, eventos, erros, diagnósticos e backups circulam.

O Scryer já tem:

- cifra de valor `enc:v1:` com `encrypt_value(key, value, label, require_key)` (`crates/scryer-infrastructure-crypto/src/config.rs:42`), que recusa gravar sem chave quando `require_key` é verdadeiro;
- redação de URL por nome de parâmetro (`crates/scryer-application/src/url_redaction.rs:21-32`), que não cobre `username` nem segmentos de caminho;
- validação de destino público com resolução de DNS e bloqueio de endereços privados, link-local e metadados (`prepare_untrusted_public_http_target`, `crates/scryer-outbound-http/src/lib.rs:1316`), que recusa `usuário:senha@host`;
- redirect revalidado a cada salto, com limite de 3, no runtime de plugins (`crates/scryer-application/src/plugins/runtime/http.rs:68-127`).

A decisão do coordenador é ser mais estrito que o `SECURITY.md` nesta área: no P0, só rede pública.

## Decisão

1. **Cifra obrigatória.** `url_encrypted` (fonte) e `url_encrypted` (versão de oferta) são gravadas com `encrypt_value(…, require_key = true)`. Sem chave de cifra, nada é gravado: `CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`. Nunca `maybe_encrypt_value`.
2. **Segredo em lugar nenhum além da coluna cifrada.** Nem chave de oferta, fingerprint, log, evento, erro, `rejections_json`, resposta GraphQL ou diagnóstico. A tela vê `displayHost` e `SecretValue { stored }`.
3. **Tipo `SecretUrl`** na crate `primescryer-m3u`, com `Debug` e `Display` redigidos. A URL em claro só existe em memória, entre o parser e a cifra.
4. **Redação ampliada** em `url_redaction.rs`: `username` entra na lista de parâmetros, e os segmentos de usuário e senha da forma Xtream são redigidos. Todo texto de erro de terceiros passa pela redação antes de ser guardado.
5. **Rede só pública.** `network_policy = public_only`. A busca usa `prepare_untrusted_public_http_target`. `private_allowed` é recusado com `CATALOG_SOURCE_NETWORK_POLICY_UNSUPPORTED` até uma ADR própria.
6. **Credencial na forma `usuário:senha@host`** é recusada (`CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS`). Credencial na query ou no caminho é aceita, porque é a forma comum dessas fontes, e fica cifrada.
7. **Redirect** revalidado a cada salto, no máximo 3 (`CATALOG_SOURCE_REDIRECT_LIMIT_EXCEEDED`). Redirect para destino privado é recusado como destino.
8. **Limites de leitura** contados durante o streaming: 512 MiB por fonte, 64 KiB por linha, 1 milhão de entradas, tempo total limitado. Nenhuma sondagem das URLs de oferta no P0; o transporte vem da extensão.
9. **Upload** pelo escalar `Upload` do GraphQL, sob o limite de 64 MiB da rota `/graphql`. O PrimeScryer não grava nem apaga arquivo no disco; o arquivo temporário é da biblioteca.
10. **Permissão.** Tudo exige `ManageCatalogSettings`; criar, alterar e apagar fonte exigem step-up (`require_config_app_permission`).

## Alternativas descartadas

- **Guardar a URL em claro e redigir na saída.** Um único caminho esquecido vaza a credencial, inclusive no backup.
- **Cifra opcional quando não há chave.** Instalações sem chave guardariam credencial em claro sem aviso.
- **Separar usuário e senha em colunas próprias.** As formas variam por provedor; o P1 com Xtream pode fazer isso no adaptador sem mudar tabela.
- **Permitir rede privada desde o P0.** Abre SSRF para a rede do operador antes de existir revisão de segurança própria.
- **Sondar cada URL de oferta para descobrir o transporte.** 500 mil requisições por sincronização e credencial em uso sem necessidade.

## Consequências

- Backup exporta as colunas `enc:v1:`; restaurar em outra instância exige a mesma chave, como as demais credenciais do Scryer.
- Um token que o provedor gira sozinho numa posição redigida não muda o fingerprint. O P0 não usa a URL da oferta; o P1 revalida a URL antes de qualquer aquisição.
- A `PSC-30` varre logs, eventos e respostas pela senha sintética da fixture e precisa achar zero ocorrências.
- Exemplos e fixtures usam só valores sintéticos (`example.invalid`, `user`/`pass`).
