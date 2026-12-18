# ADR 0004 — Segredos de fonte e política de rede

- **Estado:** proposta, versão 3 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-24`, `PSC-28`, `PSC-30`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 10 e 14.

## Contexto

URLs de fonte e de oferta carregam credencial de várias formas: userinfo, query, segmentos de caminho e tokens opacos. O fork é público, e logs, eventos, erros, diagnósticos e backups circulam. A versão 2 ainda extraía host, extensão, forma e ID de caminho da URL de oferta para a chave e para as evidências, e guardava ETag em claro. A segunda revisão mostrou que um padrão sintático não torna esses dados públicos.

O Scryer já tem cifra obrigatória (`crates/scryer-infrastructure-crypto/src/config.rs:42`), validação de destino público (`crates/scryer-outbound-http/src/lib.rs:1316`) e redirect revalidado (`crates/scryer-application/src/plugins/runtime/http.rs:68-127`). No P0, só rede pública.

## Decisão

1. **Nada da URL de oferta é persistido.** Nem URL, nem host, extensão, ID de caminho, logo, forma ou hash. A chave e os fingerprints usam só campos textuais da linha `#EXTINF`. A URL vive só em memória, num tipo com `Debug` e `Display` redigidos.
2. **URL da fonte cifrada**, com `encrypt_value(…, require_key = true)`. Sem chave, nada é gravado (`CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`). A API expõe só `SecretValue { stored }` e o nome dado pelo operador.
3. **Segredo em metadado.** Os valores sensíveis são userinfo, valores de query e segmentos de caminho da URL da fonte e de cada entrada, crus e decodificados de percent-encoding. Entrada com um deles (4 caracteres ou mais) num metadado é rejeitada (`CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`). Valor aprendido depois do primeiro lote faz reverificar o `building` antes de ativar, e o `building` nunca é lido pela API.
4. **Sem validadores HTTP.** Não há ETag, Last-Modified nem 304, e nada da resposta HTTP é guardado.
5. **Erros de terceiros** viram código e fatos tipados na fronteira. O texto e a cadeia de causas nunca são formatados para log, erro, evento ou banco.
6. **Rede só pública.** Redirect revalidado a cada salto, no máximo 3, sem cabeçalho de credencial nem cookie. Credencial em userinfo na URL da fonte é recusada (`CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS`).
7. **Permissão por operação.** Leitura, sincronização, upload, decisão e recálculo pedem `require_app_permission(ManageCatalogSettings)`. Criar, alterar, arquivar e desarquivar fonte pedem `require_config_app_permission`, com step-up.

## Alternativas descartadas

- **Redação por lista de nomes** (versão 1). Deixa passar formas desconhecidas.
- **Campos "públicos" extraídos da URL** (versão 2). Um segmento numérico, a extensão ou o host podem carregar segredo ou identificador de conta.
- **Guardar a URL de oferta cifrada.** O dry-run não a usa; o P1 relê a fonte antes de agir.
- **Rede privada no P0.** Abre SSRF para a rede do operador antes de uma revisão de segurança própria.

## Consequências

- `url_redaction.rs` não muda.
- Segredo com menos de 4 caracteres, ou em forma não coberta (base64), pode passar num metadado. É risco residual declarado.
- Restaurar o backup em outra instância exige a mesma chave de cifra.
- A `PSC-30` procura usuário e senha sintéticos em logs, eventos, erros, respostas e colunas, em várias formas (userinfo, query, caminho, fragmento, metadado, maiúsculas, percent-encoded), e precisa achar zero ocorrências.
