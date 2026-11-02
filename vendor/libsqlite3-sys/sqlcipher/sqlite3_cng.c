/*
** Heya patch (patches/libsqlite3-sys-windows-cng.patch): SQLCipher's amalgamation
** plus a crypto provider for Windows CNG (bcrypt.dll), selected with
** -DSQLCIPHER_CRYPTO_CUSTOM=sqlcipher_cng_setup. It mirrors SQLCipher's
** CommonCrypto provider: AES-256-CBC without padding, HMAC-SHA1/256/512 and
** PBKDF2 from the operating system, so Windows builds need no OpenSSL.
** Compiling in the amalgamation's translation unit keeps sqlcipher_provider
** and its constants exactly those of the bundled SQLCipher version.
*/
#include "sqlite3.c"

#if defined(SQLITE_HAS_CODEC) && defined(SQLCIPHER_CRYPTO_CUSTOM)
#include <windows.h>
#include <bcrypt.h>

#define SQLCIPHER_CNG_KEY_SZ 32
#define SQLCIPHER_CNG_BLOCK_SZ 16

int sqlcipher_cng_setup(sqlcipher_provider *p);

/* Windows 10 predefined algorithm handles: no provider lifetime to manage. */
static BCRYPT_ALG_HANDLE sqlcipher_cng_hmac_alg(int algorithm) {
  switch(algorithm) {
    case SQLCIPHER_HMAC_SHA1: return BCRYPT_HMAC_SHA1_ALG_HANDLE;
    case SQLCIPHER_HMAC_SHA256: return BCRYPT_HMAC_SHA256_ALG_HANDLE;
    case SQLCIPHER_HMAC_SHA512: return BCRYPT_HMAC_SHA512_ALG_HANDLE;
    default: return NULL;
  }
}

static BCRYPT_ALG_HANDLE sqlcipher_cng_pbkdf2_alg(int algorithm) {
  switch(algorithm) {
    case SQLCIPHER_PBKDF2_HMAC_SHA1: return BCRYPT_HMAC_SHA1_ALG_HANDLE;
    case SQLCIPHER_PBKDF2_HMAC_SHA256: return BCRYPT_HMAC_SHA256_ALG_HANDLE;
    case SQLCIPHER_PBKDF2_HMAC_SHA512: return BCRYPT_HMAC_SHA512_ALG_HANDLE;
    default: return NULL;
  }
}

static int sqlcipher_cng_add_random(void *ctx, const void *buffer, int length) {
  (void)ctx; (void)buffer; (void)length;
  return SQLITE_OK;
}

static int sqlcipher_cng_random(void *ctx, void *buffer, int length) {
  (void)ctx;
  if(buffer == NULL || length < 0) return SQLITE_ERROR;
  return BCRYPT_SUCCESS(BCryptGenRandom(NULL, (PUCHAR)buffer, (ULONG)length,
                                        BCRYPT_USE_SYSTEM_PREFERRED_RNG)) ? SQLITE_OK : SQLITE_ERROR;
}

static const char* sqlcipher_cng_get_provider_name(void *ctx) {
  (void)ctx;
  return "cng";
}

static const char* sqlcipher_cng_get_provider_version(void *ctx) {
  (void)ctx;
  return "bcrypt";
}

static int sqlcipher_cng_get_hmac_sz(void *ctx, int algorithm) {
  (void)ctx;
  switch(algorithm) {
    case SQLCIPHER_HMAC_SHA1: return 20;
    case SQLCIPHER_HMAC_SHA256: return 32;
    case SQLCIPHER_HMAC_SHA512: return 64;
    default: return 0;
  }
}

static int sqlcipher_cng_hmac(
  void *ctx, int algorithm,
  const unsigned char *hmac_key, int key_sz,
  const unsigned char *in, int in_sz,
  const unsigned char *in2, int in2_sz,
  unsigned char *out
) {
  BCRYPT_ALG_HANDLE alg = sqlcipher_cng_hmac_alg(algorithm);
  BCRYPT_HASH_HANDLE hash = NULL;
  int out_sz = sqlcipher_cng_get_hmac_sz(ctx, algorithm);
  int rc = SQLITE_ERROR;
  if(alg == NULL || in == NULL || out == NULL || key_sz < 0 || in_sz < 0 || in2_sz < 0) return SQLITE_ERROR;
  if(BCRYPT_SUCCESS(BCryptCreateHash(alg, &hash, NULL, 0, (PUCHAR)hmac_key, (ULONG)key_sz, 0))
     && BCRYPT_SUCCESS(BCryptHashData(hash, (PUCHAR)in, (ULONG)in_sz, 0))
     && (in2 == NULL || BCRYPT_SUCCESS(BCryptHashData(hash, (PUCHAR)in2, (ULONG)in2_sz, 0)))
     && BCRYPT_SUCCESS(BCryptFinishHash(hash, out, (ULONG)out_sz, 0))) {
    rc = SQLITE_OK;
  }
  if(hash != NULL) BCryptDestroyHash(hash);
  return rc;
}

static int sqlcipher_cng_kdf(
  void *ctx, int algorithm,
  const unsigned char *pass, int pass_sz,
  const unsigned char* salt, int salt_sz,
  int workfactor,
  int key_sz, unsigned char *key
) {
  BCRYPT_ALG_HANDLE alg = sqlcipher_cng_pbkdf2_alg(algorithm);
  (void)ctx;
  if(alg == NULL || key == NULL || pass_sz < 0 || salt_sz < 0 || workfactor < 1 || key_sz < 0) return SQLITE_ERROR;
  return BCRYPT_SUCCESS(BCryptDeriveKeyPBKDF2(alg, (PUCHAR)pass, (ULONG)pass_sz,
                                              (PUCHAR)salt, (ULONG)salt_sz, (ULONGLONG)workfactor,
                                              key, (ULONG)key_sz, 0)) ? SQLITE_OK : SQLITE_ERROR;
}

static int sqlcipher_cng_cipher(
  void *ctx, int mode,
  const unsigned char *key, int key_sz,
  const unsigned char *iv,
  const unsigned char *in, int in_sz,
  unsigned char *out
) {
  BCRYPT_KEY_HANDLE handle = NULL;
  UCHAR chain[SQLCIPHER_CNG_BLOCK_SZ];
  ULONG done = 0;
  NTSTATUS status;
  (void)ctx;
  if(key == NULL || iv == NULL || in == NULL || out == NULL || key_sz != SQLCIPHER_CNG_KEY_SZ
     || in_sz < 0 || in_sz % SQLCIPHER_CNG_BLOCK_SZ != 0) return SQLITE_ERROR;
  /* CNG advances the chaining value in place; the caller's IV must not change. */
  memcpy(chain, iv, sizeof(chain));
  status = BCryptGenerateSymmetricKey(BCRYPT_AES_CBC_ALG_HANDLE, &handle, NULL, 0,
                                      (PUCHAR)key, (ULONG)key_sz, 0);
  if(BCRYPT_SUCCESS(status)) {
    /* Flags 0: SQLCipher pages are whole blocks, so no padding is added or removed. */
    status = mode == SQLCIPHER_ENCRYPT
      ? BCryptEncrypt(handle, (PUCHAR)in, (ULONG)in_sz, NULL, chain, sizeof(chain), out, (ULONG)in_sz, &done, 0)
      : BCryptDecrypt(handle, (PUCHAR)in, (ULONG)in_sz, NULL, chain, sizeof(chain), out, (ULONG)in_sz, &done, 0);
    BCryptDestroyKey(handle);
  }
  return BCRYPT_SUCCESS(status) && done == (ULONG)in_sz ? SQLITE_OK : SQLITE_ERROR;
}

static const char* sqlcipher_cng_get_cipher(void *ctx) {
  (void)ctx;
  return "aes-256-cbc";
}

static int sqlcipher_cng_get_key_sz(void *ctx) {
  (void)ctx;
  return SQLCIPHER_CNG_KEY_SZ;
}

static int sqlcipher_cng_get_iv_sz(void *ctx) {
  (void)ctx;
  return SQLCIPHER_CNG_BLOCK_SZ;
}

static int sqlcipher_cng_get_block_sz(void *ctx) {
  (void)ctx;
  return SQLCIPHER_CNG_BLOCK_SZ;
}

static int sqlcipher_cng_ctx_init(void **ctx) {
  (void)ctx;
  return SQLITE_OK;
}

static int sqlcipher_cng_ctx_free(void **ctx) {
  (void)ctx;
  return SQLITE_OK;
}

static int sqlcipher_cng_fips_status(void *ctx) {
  (void)ctx;
  return 0;
}

int sqlcipher_cng_setup(sqlcipher_provider *p) {
  p->init = NULL;
  p->shutdown = NULL;
  p->random = sqlcipher_cng_random;
  p->get_provider_name = sqlcipher_cng_get_provider_name;
  p->hmac = sqlcipher_cng_hmac;
  p->kdf = sqlcipher_cng_kdf;
  p->cipher = sqlcipher_cng_cipher;
  p->get_cipher = sqlcipher_cng_get_cipher;
  p->get_key_sz = sqlcipher_cng_get_key_sz;
  p->get_iv_sz = sqlcipher_cng_get_iv_sz;
  p->get_block_sz = sqlcipher_cng_get_block_sz;
  p->get_hmac_sz = sqlcipher_cng_get_hmac_sz;
  p->ctx_init = sqlcipher_cng_ctx_init;
  p->ctx_free = sqlcipher_cng_ctx_free;
  p->add_random = sqlcipher_cng_add_random;
  p->fips_status = sqlcipher_cng_fips_status;
  p->get_provider_version = sqlcipher_cng_get_provider_version;
  return SQLITE_OK;
}

#endif
