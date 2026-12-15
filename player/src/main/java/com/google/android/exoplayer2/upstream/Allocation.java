/*
 * Copyright (C) 2016 The Android Open Source Project
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */
package com.google.android.exoplayer2.upstream;

import java.nio.ByteBuffer;
import java.util.concurrent.atomic.AtomicLong;
import xyz.doikki.videoplayer.player.NativeRangeBuffer;

/**
 * An allocation within a byte array.
 *
 * <p>The allocation's length is obtained by calling {@link
 * Allocator#getIndividualAllocationLength()} on the {@link Allocator} from which it was obtained.
 *
 * @deprecated com.google.android.exoplayer2 is deprecated. Please migrate to androidx.media3 (which
 *     contains the same ExoPlayer code). See <a
 *     href="https://developer.android.com/guide/topics/media/media3/getting-started/migration-guide">the
 *     migration guide</a> for more details, including a script to help with the migration.
 */
@Deprecated
public final class Allocation {
  private static final byte[] EMPTY = new byte[0];
  private static final long NATIVE_LIMIT = 96L * 1024 * 1024;
  private static final AtomicLong NATIVE_BYTES = new AtomicLong();
  private NativeRangeBuffer nativeStorage;
  private ByteBuffer nativeRead;
  private ByteBuffer nativeWrite;
  private int nativeCapacity;

  /**
   * The array containing the allocated space. The allocated space might not be at the start of the
   * array, and so {@link #offset} must be used when indexing into it.
   */
  public final byte[] data;

  /** The offset of the allocated space in {@link #data}. */
  public final int offset;

  /**
   * @param data The array containing the allocated space.
   * @param offset The offset of the allocated space in {@code data}.
   */
  public Allocation(byte[] data, int offset) {
    this.data = data;
    this.offset = offset;
  }

  static Allocation create(int length) {
    long total = NATIVE_BYTES.addAndGet(length);
    NativeRangeBuffer storage = total <= NATIVE_LIMIT ? NativeRangeBuffer.allocate(length) : null;
    if (storage == null) {
      NATIVE_BYTES.addAndGet(-length);
      return new Allocation(new byte[length], 0);
    }
    try {
      Allocation result = new Allocation(EMPTY, 0);
      result.nativeStorage = storage;
      result.nativeCapacity = length;
      result.nativeRead = storage.writableBuffer().duplicate();
      result.nativeWrite = storage.writableBuffer();
      return result;
    } catch (OutOfMemoryError error) {
      storage.close();
      NATIVE_BYTES.addAndGet(-length);
      throw error;
    }
  }

  public boolean isNative() {
    return nativeStorage != null;
  }

  public void write(int position, byte[] source, int sourceOffset, int length) {
    if (nativeWrite != null) {
      nativeWrite.position(position);
      nativeWrite.put(source, sourceOffset, length);
    } else {
      System.arraycopy(source, sourceOffset, data, position, length);
    }
  }

  public void read(int position, ByteBuffer target, int length) {
    if (nativeRead != null) {
      nativeRead.limit(nativeCapacity);
      nativeRead.position(position);
      nativeRead.limit(position + length);
      target.put(nativeRead);
    } else {
      target.put(data, position, length);
    }
  }

  public void read(int position, byte[] target, int targetOffset, int length) {
    if (nativeRead != null) {
      nativeRead.limit(nativeCapacity);
      nativeRead.position(position);
      nativeRead.get(target, targetOffset, length);
    } else {
      System.arraycopy(data, position, target, targetOffset, length);
    }
  }

  void dispose() {
    if (nativeStorage != null) {
      nativeStorage.close();
      NATIVE_BYTES.addAndGet(-nativeCapacity);
      nativeStorage = null;
      nativeRead = null;
      nativeWrite = null;
    }
  }
}
