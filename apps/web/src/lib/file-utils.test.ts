// @vitest-environment node
import { describe, expect, it } from 'vitest'
import { extensionToLanguage, isImageFile, isTextFile } from './file-utils'

describe('file-utils', () => {
  it('maps extensions, dotfiles, and unknown names to Monaco languages', () => {
    expect(extensionToLanguage('config.yaml')).toBe('yaml')
    expect(extensionToLanguage('my.config.yml')).toBe('yaml')
    expect(extensionToLanguage('main.rs')).toBe('rust')
    expect(extensionToLanguage('Dockerfile')).toBe('dockerfile')
    expect(extensionToLanguage('Makefile')).toBe('makefile')
    expect(extensionToLanguage('file.xyz')).toBe('plaintext')
  })

  it('distinguishes editable text files from binary archives', () => {
    expect(isTextFile('config.toml')).toBe(true)
    expect(isTextFile('nginx.conf')).toBe(true)
    expect(isTextFile('image.png')).toBe(false)
    expect(isTextFile('backup.tar.gz')).toBe(false)
  })

  it('classifies raster images while keeping SVG as editable text', () => {
    expect(isImageFile('photo.webp')).toBe(true)
    expect(isImageFile('icon.png')).toBe(true)
    expect(isImageFile('logo.svg')).toBe(false)
    expect(isImageFile('doc.pdf')).toBe(false)
  })
})
