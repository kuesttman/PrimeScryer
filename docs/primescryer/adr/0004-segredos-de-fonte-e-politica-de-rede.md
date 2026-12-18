# ADR 0004 — Segredos de fonte e política de rede

- **Estado:** proposta, versão 2 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-24`, `PSC-28`, `PSC-30`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 10, 16 e 18.

## Contexto

URLs de fonte e de oferta carregam credencial de várias formas: userinfo, query, segmentos de caminho e tokens opacos. O fork é público, e logs, eventos, erros, diagnósticos e backups circulam.

A versão 1 confiava em redação por lista de nomes (`crates/scryer-application/src/url_redaction.rs:21-32`, `:91-110`), que só troca parâmetros conhecidos e userinfo e preserva o resto: caminho, outros parâmetros e fragmento. A revisão mostrou que isso não garante nada para formas desconhecidas, que o fingerprint de URL "redigida" ainda deriva de dados opacos, e que metadados e erros de terceiros podem carregar o segredo.

O Scryer já tem cifra obrigatória (`encrypt_value(key, value, label, require_key)`, `crates/scryer-infrastructure-crypto/src/config.rs:42`), validação de destino público (`crates/scryer-outbound-http/src/lib.rs:1316`) e redirect revalidado (`crates/scryer-application/src/plugins/runtime/http.rs:68-127`). A decisão do coordenador é ser mais estrito que o `SECURITY.md` aqui: no P0, só rede pública.

## Decisão

1. **Negar por padrão.** O que é observável (log, evento, erro, fingerprint, `rejections_json`, resposta GraphQL, diagnóstico) sai só de campos estruturados permitidos: esquema, host canônico, forma reconhecida da URL, id público (só dígitos, só no esquema `provider`), extensão, metadados saneados, códigos e fatos tipados.
2. **Nada derivado de pedaços da URL bruta.** Caminho, query, fragmento e userinfo nunca saem nem entram em hash, chave ou fingerprint.
3. **Cifra obrigatória.** `url_encrypted` da fonte e das variantes com `encrypt_value(…, require_key = true)`. Sem chave, nada é gravado (`CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`).
4. **`SecretUrl`** na crate `primescryer-m3u`, com `Debug` e `Display` redigidos. A URL em claro só existe em memória.
5. **Segredo em metadado.** O adaptador conhece os valores sensíveis da fonte (userinfo, valores de query, segmentos de usuário e senha da forma Xtream). Entrada cujo metadado contém um deles (4 caracteres ou mais) é rejeitada com `CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`. `tvg-id` com valor sensível é tratado como ausente.
6. **Erros de terceiros** são classificados uma vez, na fronteira, em código e fatos tipados. O texto nunca é guardado, logado nem emitido. Erro do `reqwest` usa `without_url()`.
7. **Rede só pública** (`network_policy = public_only`). Redirect revalidado a cada salto, no máximo 3. A requisição não envia cabeçalho de credencial nem cookie, então nada é encaminhado entre origens. `Location` com userinfo é recusado e nunca é logado.
8. **Credencial em userinfo** na URL da fonte é recusada (`CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS`). Na query ou no caminho é aceita, porque é a forma comum dessas fontes, e fica cifrada.
9. **Limites** contados durante a leitura: 512 MiB, 64 KiB por linha, 1 milhão de entradas, tempo total. Nenhuma sondagem das URLs de oferta no P0.
10. **Permissão por operação.** Leitura, sincronização, upload, revisão e plano: `ManageCatalogSettings` por `require_app_permission`. Criar e alterar fonte (URL, intervalo, habilitação, rede), mudar o modo de aquisição e apagar fonte: `require_config_app_permission`, com step-up.

## Alternativas descartadas

- **Redação por lista de nomes como garantia** (versão 1). Deixa passar formas desconhecidas.
- **Fingerprint da URL redigida.** Ainda deriva de partes opacas da URL.
- **Guardar a URL em claro e redigir na saída.** Um caminho esquecido vaza, inclusive no backup.
- **Cifra opcional sem chave.** Instalações sem chave guardariam credencial em claro.
- **Rede privada no P0.** Abre SSRF para a rede do operador antes de uma revisão de segurança própria.
- **Sondar cada URL de oferta.** 500 mil requisições por leitura, com credencial em uso sem necessidade.

## Consequências

- A mudança em `url_redaction.rs` prevista na versão 1 deixa de ser necessária.
- Um token girado dentro da URL não muda chave nem fingerprint. O P0 não usa a URL de oferta; o P1 relê a fonte antes de agir.
- Segredo com menos de 4 caracteres não é detectável em metadado (risco residual). Uma senha que coincide com texto comum faz entradas serem rejeitadas; as contagens por código mostram isso ao operador.
- Backup exporta as colunas `enc:v1:`; restaurar em outra instância exige a mesma chave.
- A `PSC-30` varre logs, eventos, erros e respostas por usuário e senha sintéticos em várias formas (userinfo, query, caminho, fragmento, metadado, maiúsculas, percent-encoded, base64) e precisa achar zero ocorrências.
